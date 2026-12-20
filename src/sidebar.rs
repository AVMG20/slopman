//! Sidebar tree of folders + requests. OWNER: shell agent.
use crate::actions::{ImportCurl, ImportOpenApi, CollapseSelected, DeleteItem, DuplicateItem, ExpandSelected, NewFolder, NewRequest, OpenSelected, RenameItem, SelectNext, SelectPrev};
use crate::assets::AppIcon;
use crate::state::{self, Item, Tree};
use crate::theme::{method_color, method_short, palette};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dialog::AlertDialog;
use gpui_component::input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_component::notification::Notification;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use slopman_core::{Id, Method};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

const ROW_H: Pixels = px(28.);
const INDENT: f32 = 14.;
const BASE_PAD: f32 = 10.;

pub enum SidebarEvent {
    /// Open (or activate) the tab for this item. `focus_url` is set for freshly created requests.
    /// `preview` opens it in the reusable preview tab (single click while browsing).
    Open { item: Item, focus_url: bool, preview: bool },
    /// These items no longer exist: close their tabs.
    Removed(Vec<Item>),
    /// Items were renamed or moved: tab views holding a copy must reload.
    Modified(Vec<Item>),
    /// Tree reloaded (names/methods may have changed).
    TreeChanged,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

struct Row {
    item: Item,
    depth: usize,
    name: SharedString,
    method: Option<Method>,
    expanded: bool,
}

struct Rename {
    item: Item,
    input: Entity<InputState>,
    _subscription: Subscription,
}

/// Payload of a tree drag.
#[derive(Clone)]
pub struct DraggedItem {
    item: Item,
    name: SharedString,
    method: Option<Method>,
}

impl Render for DraggedItem {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .h(px(24.))
            .px_2()
            .gap_1p5()
            .rounded(px(4.))
            .bg(rgb(palette::SELECTED))
            .border_1()
            .border_color(rgb(palette::BORDER))
            .text_size(px(14.))
            .text_color(rgb(palette::TEXT))
            .opacity(0.9)
            .map(|el| match self.method {
                Some(m) => el.child(method_label(m, cx)),
                None => el.child(Icon::new(IconName::Folder).size(px(13.)).text_color(rgb(palette::MUTED))),
            })
            .child(self.name.clone())
    }
}

pub struct Sidebar {
    tree: Rc<Tree>,
    rows: Vec<Row>,
    /// Item of the active tab (highlighted).
    active: Option<Item>,
    /// Last item clicked in the tree; decides where new requests go.
    selected: Option<Item>,
    filter: Entity<InputState>,
    filter_text: String,
    rename: Option<Rename>,
    focus_handle: FocusHandle,
    tree_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Sidebar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter").clean_on_escape());
        let sub = cx.subscribe_in(&filter, window, |this, input, ev: &InputEvent, _window, cx| {
            if let InputEvent::Change = ev {
                let text = input.read(cx).value().trim().to_lowercase();
                if text != this.filter_text {
                    this.filter_text = text;
                    this.rebuild_rows();
                    cx.notify();
                }
            }
        });
        let mut this = Self {
            tree: Rc::new(Tree::default()),
            rows: Vec::new(),
            active: None,
            selected: None,
            filter,
            filter_text: String::new(),
            rename: None,
            focus_handle: cx.focus_handle(),
            tree_scroll: ScrollHandle::new(),
            _subscriptions: vec![sub],
        };
        this.reload_tree(cx);
        this
    }

    pub fn tree(&self) -> Rc<Tree> {
        self.tree.clone()
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Re-reads folders and requests from the database.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_tree(cx);
        cx.emit(SidebarEvent::TreeChanged);
        cx.notify();
    }

    fn reload_tree(&mut self, cx: &mut Context<Self>) {
        self.tree = Rc::new(Tree::load(&state::db(cx)));
        if self.selected.is_some_and(|s| !self.tree.contains(s)) {
            self.selected = None;
        }
        self.rebuild_rows();
    }

    /// Highlights the item of the active tab.
    pub fn set_active(&mut self, item: Option<Item>, cx: &mut Context<Self>) {
        if self.active != item {
            self.active = item;
            if item.is_some() {
                self.selected = item;
            }
            cx.notify();
        }
    }

    /// Expands all folders above `item` so it is visible.
    pub fn reveal(&mut self, item: Item, cx: &mut Context<Self>) {
        let parent = match item {
            Item::Request(id) => self.tree.request(id).and_then(|r| r.folder_id),
            Item::Folder(id) => self.tree.folder(id).and_then(|f| f.parent_id),
        };
        let db = state::db(cx);
        let mut changed = false;
        for id in self.tree.folder_path(parent) {
            if self.tree.folder(id).is_some_and(|f| !f.expanded) {
                db.set_folder_expanded(id, true).ok();
                changed = true;
            }
        }
        if changed {
            self.reload_tree(cx);
            cx.notify();
        }
    }

    // ---------------------------------------------------------------- rows

    fn rebuild_rows(&mut self) {
        let tree = self.tree.clone();
        let mut rows = Vec::new();
        if self.filter_text.is_empty() {
            push_rows(&tree, None, 0, &mut rows, &|_| true, &|f| f.expanded, &|_| true);
        } else {
            let q = self.filter_text.as_str();
            let matched_folders: HashSet<Id> =
                tree.folders.iter().filter(|f| f.name.to_lowercase().contains(q)).map(|f| f.id).collect();
            let in_matched = |folder: Option<Id>| tree.folder_path(folder).iter().any(|id| matched_folders.contains(id));
            let visible_requests: HashSet<Id> = tree
                .requests
                .iter()
                .filter(|r| r.name.to_lowercase().contains(q) || in_matched(r.folder_id))
                .map(|r| r.id)
                .collect();
            let mut visible_folders: HashSet<Id> = HashSet::new();
            for f in &tree.folders {
                if matched_folders.contains(&f.id) || in_matched(Some(f.id)) {
                    visible_folders.extend(tree.folder_path(Some(f.id)));
                }
            }
            for r in &tree.requests {
                if visible_requests.contains(&r.id) {
                    visible_folders.extend(tree.folder_path(r.folder_id));
                }
            }
            push_rows(
                &tree,
                None,
                0,
                &mut rows,
                &|f| visible_folders.contains(&f.id),
                &|_| true,
                &|r| visible_requests.contains(&r.id),
            );
        }
        self.rows = rows;
    }

    // ---------------------------------------------------------------- actions

    /// Folder that new items go into: the selected folder, or the folder of the selected request.
    fn target_folder(&self) -> Option<Id> {
        match self.selected? {
            Item::Folder(id) => self.tree.folder(id).map(|f| f.id),
            Item::Request(id) => self.tree.request(id).and_then(|r| r.folder_id),
        }
    }

    pub fn new_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.target_folder();
        self.new_request_in(folder, window, cx);
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.target_folder();
        self.new_folder_in(parent, window, cx);
    }

    fn new_request_in(&mut self, folder: Option<Id>, window: &mut Window, cx: &mut Context<Self>) {
        let db = state::db(cx);
        match db.create_request(folder, "New Request") {
            Ok(req) => {
                if let Some(f) = folder {
                    db.set_folder_expanded(f, true).ok();
                }
                let item = Item::Request(req.id);
                self.clear_filter_if_hidden(window, cx);
                self.reload(cx);
                self.reveal(item, cx);
                self.selected = Some(item);
                cx.emit(SidebarEvent::Open { item, focus_url: true, preview: false });
            }
            Err(err) => notify_error(window, cx, format!("Could not create request: {err:#}")),
        }
    }

    fn new_folder_in(&mut self, parent: Option<Id>, window: &mut Window, cx: &mut Context<Self>) {
        let db = state::db(cx);
        match db.create_folder(parent, "New Folder") {
            Ok(folder) => {
                if let Some(p) = parent {
                    db.set_folder_expanded(p, true).ok();
                }
                let item = Item::Folder(folder.id);
                self.clear_filter_if_hidden(window, cx);
                self.reload(cx);
                self.reveal(item, cx);
                self.selected = Some(item);
                self.start_rename(item, window, cx);
            }
            Err(err) => notify_error(window, cx, format!("Could not create folder: {err:#}")),
        }
    }

    fn clear_filter_if_hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.filter_text.is_empty() {
            self.filter_text.clear();
            self.filter.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn toggle_folder(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(folder) = self.tree.folder(id) else { return };
        if !self.filter_text.is_empty() {
            return; // everything is expanded while filtering
        }
        let expanded = !folder.expanded;
        if let Err(err) = state::db(cx).set_folder_expanded(id, expanded) {
            eprintln!("slopman: could not save folder state: {err:#}");
        }
        self.reload_tree(cx);
        cx.notify();
    }

    fn start_rename(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, _)) = self.tree.label(item) else { return };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_rename(window, cx),
            _ => {}
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.rename = Some(Rename { item, input, _subscription: sub });
        cx.notify();
    }

    fn commit_rename(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.rename.take() else { return };
        let name = rename.input.read(cx).value().trim().to_string();
        let old = self.tree.label(rename.item).map(|(n, _)| n);
        if !name.is_empty() && old.as_deref() != Some(name.as_str()) {
            let db = state::db(cx);
            let res = match rename.item {
                Item::Request(id) => db.rename_request(id, &name),
                Item::Folder(id) => db.rename_folder(id, &name),
            };
            if let Err(err) = res {
                eprintln!("slopman: rename failed: {err:#}");
            }
            self.reload(cx);
            cx.emit(SidebarEvent::Modified(vec![rename.item]));
        }
        cx.notify();
    }

    pub fn rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.selected.or(self.active) {
            self.start_rename(item, window, cx);
        }
    }

    pub fn duplicate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.selected.or(self.active) {
            self.duplicate(item, window, cx);
        }
    }

    pub fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.selected {
            self.delete(item, window, cx);
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let current = self.selected.and_then(|sel| self.rows.iter().position(|r| r.item == sel));
        let next = match current {
            Some(ix) => (ix as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize,
            None => 0,
        };
        self.selected = Some(self.rows[next].item);
        self.tree_scroll.scroll_to_item(next);
        cx.notify();
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        match self.selected {
            Some(item @ Item::Request(_)) => cx.emit(SidebarEvent::Open { item, focus_url: false, preview: true }),
            Some(Item::Folder(id)) => self.toggle_folder(id, cx),
            None => {}
        }
    }

    fn set_selected_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if let Some(Item::Folder(id)) = self.selected
            && self.rows.iter().any(|r| r.item == Item::Folder(id) && r.expanded != expanded)
        {
            self.toggle_folder(id, cx);
        }
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.rename.take().is_some() {
            cx.notify();
        }
    }

    fn duplicate(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let created = match item {
            Item::Request(id) => state::db(cx).duplicate_request(id).map(|r| Item::Request(r.id)),
            Item::Folder(id) => state::db(cx).duplicate_folder(id).map(|f| Item::Folder(f.id)),
        };
        match created {
            Ok(new_item) => {
                self.reload(cx);
                self.selected = Some(new_item);
                cx.emit(SidebarEvent::Open { item: new_item, focus_url: false, preview: false });
            }
            Err(err) => notify_error(window, cx, format!("Could not duplicate: {err:#}")),
        }
    }

    fn copy_as_curl(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let db = state::db(cx);
        let result = db.get_request(id).and_then(|req| {
            let ctx = db.resolve_context(&req)?;
            let prepared = slopman_core::http::prepare(&req, &ctx)?;
            Ok(slopman_core::http::to_curl(&prepared))
        });
        match result {
            Ok(curl) => {
                cx.write_to_clipboard(ClipboardItem::new_string(curl));
                window.push_notification(Notification::success("Copied as cURL"), cx);
            }
            Err(err) => notify_error(window, cx, format!("Could not build cURL: {err:#}")),
        }
    }

    fn delete(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        match item {
            Item::Request(id) => {
                let Some(req) = self.tree.request(id) else { return };
                let description = format!("Delete request “{}”?", req.name);
                let weak = cx.entity().downgrade();
                window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                    let weak = weak.clone();
                    alert
                        .confirm()
                        .width(px(380.))
                        .title("Delete request")
                        .description(description.clone())
                        .ok_text("Delete")
                        .ok_variant(gpui_component::button::ButtonVariant::Danger)
                        .on_ok(move |_, window, cx| {
                            weak.update(cx, |this, cx| this.delete_request_now(id, window, cx)).ok();
                            true
                        })
                });
            }
            Item::Folder(id) => {
                let Some(folder) = self.tree.folder(id) else { return };
                let count = self.tree.request_count_within(id);
                let description = match count {
                    0 => format!("Delete folder “{}”?", folder.name),
                    1 => format!("Delete folder “{}” and 1 request?", folder.name),
                    n => format!("Delete folder “{}” and {n} requests?", folder.name),
                };
                let weak = cx.entity().downgrade();
                window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                    let weak = weak.clone();
                    alert
                        .confirm()
                        .width(px(380.))
                        .title("Delete folder")
                        .description(description.clone())
                        .ok_text("Delete")
                        .ok_variant(gpui_component::button::ButtonVariant::Danger)
                        .on_ok(move |_, window, cx| {
                            weak.update(cx, |this, cx| this.delete_folder_now(id, window, cx)).ok();
                            true
                        })
                });
            }
        }
    }

    fn delete_request_now(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = state::db(cx).delete_request(id) {
            notify_error(window, cx, format!("Could not delete: {err:#}"));
            return;
        }
        self.reload(cx);
        cx.emit(SidebarEvent::Removed(vec![Item::Request(id)]));
    }

    fn delete_folder_now(&mut self, id: Id, window: &mut Window, cx: &mut Context<Self>) {
        let tree = self.tree.clone();
        let mut removed: Vec<Item> = tree
            .folders
            .iter()
            .filter(|f| tree.is_within(Some(f.id), id))
            .map(|f| Item::Folder(f.id))
            .collect();
        removed.extend(tree.requests.iter().filter(|r| tree.is_within(r.folder_id, id)).map(|r| Item::Request(r.id)));
        if let Err(err) = state::db(cx).delete_folder(id) {
            notify_error(window, cx, format!("Could not delete folder: {err:#}"));
            return;
        }
        self.reload(cx);
        cx.emit(SidebarEvent::Removed(removed));
    }

    /// Opens the "Import cURL" dialog; the request goes into the current target folder.
    pub fn import_curl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| TextareaState::new(window, cx).placeholder("curl 'https://api.example.com/items' -H 'Accept: application/json'"));
        let weak = cx.entity().downgrade();
        let first = Cell::new(true);
        window.open_alert_dialog(cx, move |alert: AlertDialog, window, cx| {
            if first.replace(false) {
                input.update(cx, |input, cx| input.focus(window, cx));
            }
            let input_ok = input.clone();
            let weak = weak.clone();
            alert
                .confirm()
                .width(px(580.))
                .title("Import cURL")
                .description("Paste a curl command, e.g. from “Copy as cURL” in the browser devtools.")
                .child(div().w_full().pt_1().child(Textarea::new(&input).h(px(180.))))
                .ok_text("Import")
                .on_ok(move |_, window, cx| {
                    let text = input_ok.read(cx).value().to_string();
                    weak.update(cx, |this, cx| this.finish_import(&text, window, cx)).unwrap_or(true)
                })
        });
    }

    /// Pick an OpenAPI / Swagger file (JSON or YAML) and import it as a new folder at the root.
    pub fn import_openapi(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let parsed = cx
                .background_spawn(async move {
                    let text = std::fs::read_to_string(&path)
                        .map_err(|e| anyhow::anyhow!("Could not read {}: {e}", path.display()))?;
                    slopman_core::openapi::parse(&text)
                })
                .await;
            this.update_in(cx, |this, window, cx| match parsed {
                Ok(spec) => this.finish_openapi_import(spec, window, cx),
                Err(err) => notify_error(window, cx, format!("Could not import OpenAPI: {err:#}")),
            })
            .ok();
        })
        .detach();
    }

    fn finish_openapi_import(
        &mut self,
        spec: slopman_core::openapi::ImportedSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match state::db(cx).import_openapi(None, &spec) {
            Ok(folder) => {
                let item = Item::Folder(folder.id);
                self.reload(cx);
                self.reveal(item, cx);
                self.selected = Some(item);
                cx.emit(SidebarEvent::Open { item, focus_url: false, preview: false });
                let message = format!("Imported “{}” — {} requests", folder.name, spec.request_count());
                window.push_notification(Notification::success(message), cx);
            }
            Err(err) => notify_error(window, cx, format!("Could not save import: {err:#}")),
        }
    }

    /// Returns true if the dialog may close.
    fn finish_import(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if text.trim().is_empty() {
            return true;
        }
        let mut req = match slopman_core::http::parse_curl(text) {
            Ok(req) => req,
            Err(err) => {
                notify_error(window, cx, format!("Could not parse cURL: {err:#}"));
                return false;
            }
        };
        if req.name.trim().is_empty() {
            req.name = name_from_url(&req.url);
        }
        let folder = self.target_folder();
        match state::db(cx).insert_request(folder, &req) {
            Ok(saved) => {
                if let Some(f) = folder {
                    state::db(cx).set_folder_expanded(f, true).ok();
                }
                let item = Item::Request(saved.id);
                self.reload(cx);
                self.reveal(item, cx);
                self.selected = Some(item);
                cx.emit(SidebarEvent::Open { item, focus_url: false, preview: false });
                window.push_notification(Notification::success(format!("Imported “{}”", saved.name)), cx);
                true
            }
            Err(err) => {
                notify_error(window, cx, format!("Could not save request: {err:#}"));
                false
            }
        }
    }

    // ---------------------------------------------------------------- drag & drop

    /// Whether `dragged` may be dropped into `target` folder (None = root).
    fn can_move(tree: &Tree, dragged: Item, target: Option<Id>) -> bool {
        match dragged {
            Item::Request(_) => true,
            Item::Folder(id) => !tree.is_within(target, id),
        }
    }

    /// Drop `dragged` into `folder` (None = root). `before` = sibling item to insert before.
    fn drop_into(&mut self, dragged: Item, folder: Option<Id>, before: Option<Id>, window: &mut Window, cx: &mut Context<Self>) {
        if !Self::can_move(&self.tree, dragged, folder) {
            return;
        }
        let db = state::db(cx);
        let mut parent_changed = true;
        let result = match dragged {
            Item::Request(id) => {
                if before == Some(id) {
                    return;
                }
                let siblings: Vec<Id> = self.tree.child_requests(folder).map(|r| r.id).filter(|&r| r != id).collect();
                let index = before.and_then(|b| siblings.iter().position(|&s| s == b)).unwrap_or(siblings.len());
                db.move_request(id, folder, index)
            }
            Item::Folder(id) => {
                if before == Some(id) {
                    return;
                }
                let same_parent = self.tree.folder(id).is_some_and(|f| f.parent_id == folder);
                let siblings: Vec<Id> = self.tree.child_folders(folder).map(|f| f.id).filter(|&f| f != id).collect();
                let index = before.and_then(|b| siblings.iter().position(|&s| s == b)).unwrap_or(siblings.len());
                if same_parent && self.tree.child_folders(folder).position(|f| f.id == id) == Some(index) {
                    return;
                }
                parent_changed = !same_parent;
                db.move_folder(id, folder, index)
            }
        };
        match result {
            Ok(()) => {
                if parent_changed && let Some(f) = folder {
                    db.set_folder_expanded(f, true).ok();
                }
                self.reload(cx);
                // Moved requests change folder (inherited vars); views must reload.
                if parent_changed {
                    let mut moved = vec![dragged];
                    if let Item::Folder(fid) = dragged {
                        let tree = self.tree.clone();
                        moved.extend(tree.requests.iter().filter(|r| tree.is_within(r.folder_id, fid)).map(|r| Item::Request(r.id)));
                        moved.extend(tree.folders.iter().filter(|f| f.id != fid && tree.is_within(Some(f.id), fid)).map(|f| Item::Folder(f.id)));
                    }
                    cx.emit(SidebarEvent::Modified(moved));
                }
            }
            Err(err) => notify_error(window, cx, format!("Could not move: {err:#}")),
        }
    }

    // ---------------------------------------------------------------- render

    fn render_row(&self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let item = row.item;
        let is_active = self.active == Some(item);
        let is_selected = !is_active && self.selected == Some(item);
        let renaming = self.rename.as_ref().filter(|r| r.item == item);
        let weak = cx.entity().downgrade();
        let tree = self.tree.clone();
        let pad = px(BASE_PAD + row.depth as f32 * INDENT);
        let muted: Hsla = rgb(palette::MUTED).into();

        let id = ElementId::Name(format!("tree-{}", item.encode()).into());
        let drop_folder = match item {
            Item::Folder(id) => Some(id),
            Item::Request(id) => tree.request(id).and_then(|r| r.folder_id),
        };
        let before = match item {
            Item::Request(id) => Some(id),
            Item::Folder(_) => None,
        };

        let mut el = h_flex()
            .id(id)
            .h(ROW_H)
            .w_full()
            .flex_none()
            .pl(pad)
            .pr(px(8.))
            .gap(px(6.))
            .text_size(px(14.))
            .cursor_default()
            .map(|el| {
                if is_active {
                    el.bg(rgb(palette::SELECTED))
                } else if is_selected {
                    el.bg(rgb(palette::ELEVATED)).hover(|s| s.bg(rgb(palette::SELECTED)))
                } else {
                    el.hover(|s| s.bg(rgb(palette::ELEVATED)))
                }
            })
            .text_color(rgb(palette::TEXT));

        // Leading: chevron + folder icon, or spacer + method label.
        match item {
            Item::Folder(_) => {
                el = el
                    .child(
                        Icon::new(if row.expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                            .size(px(12.))
                            .text_color(muted),
                    )
                    .child(
                        Icon::new(if row.expanded { IconName::FolderOpen } else { IconName::FolderClosed })
                            .size(px(14.))
                            .text_color(muted),
                    );
            }
            Item::Request(_) => {
                el = el.child(div().w(px(12.)).flex_none());
                if let Some(m) = row.method {
                    el = el.child(method_label(m, cx));
                }
            }
        }

        // Name or inline rename input.
        if let Some(rename) = renaming {
            el = el.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(rgb(palette::ACCENT))
                    .bg(rgb(palette::BG))
                    .on_action(cx.listener(|this, _: &Escape, _window, cx| this.cancel_rename(cx)))
                    .child(Input::new(&rename.input).small().appearance(false)),
            );
        } else {
            el = el.child(div().flex_1().min_w_0().truncate().child(row.name.clone()));
        }

        // Clicks.
        el = el.on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
            if this.rename.as_ref().is_some_and(|r| r.item == item) {
                return;
            }
            this.selected = Some(item);
            window.focus(&this.focus_handle, cx);
            match item {
                Item::Folder(id) => {
                    this.toggle_folder(id, cx);
                    if ev.click_count() >= 2 {
                        cx.emit(SidebarEvent::Open { item, focus_url: false, preview: false });
                    }
                }
                Item::Request(_) => {
                    let preview = ev.click_count() < 2;
                    cx.emit(SidebarEvent::Open { item, focus_url: false, preview });
                }
            }
            let _ = window;
            cx.notify();
        }));

        // Drag & drop.
        if renaming.is_none() {
            el = el.on_drag(
                DraggedItem { item, name: row.name.clone(), method: row.method },
                |dragged, _, _, cx| cx.new(|_| dragged.clone()),
            );
        }
        let tree_for_drop = tree.clone();
        el = el
            .can_drop(move |any, _, _| {
                any.downcast_ref::<DraggedItem>()
                    .is_some_and(|d| d.item != item && Self::can_move(&tree_for_drop, d.item, drop_folder))
            })
            .drag_over::<DraggedItem>(move |style, _, _, _| match item {
                Item::Folder(_) => style.bg(rgba(0x4f8ff726)),
                Item::Request(_) => style.border_t_1().border_color(rgb(palette::ACCENT)),
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedItem, window, cx| {
                this.drop_into(dragged.item, drop_folder, before, window, cx);
            }));

        if let Item::Folder(target_id) = item {
            let target_parent = tree.folder(target_id).and_then(|f| f.parent_id);
            let tree_for_before = tree.clone();
            el = el.relative().child(
                div()
                    .id(("drop-before-folder", target_id as usize))
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(6.))
                    .can_drop(move |any, _, _| {
                        any.downcast_ref::<DraggedItem>().is_some_and(|d| {
                            matches!(d.item, Item::Folder(fid) if fid != target_id)
                                && Self::can_move(&tree_for_before, d.item, target_parent)
                        })
                    })
                    .drag_over::<DraggedItem>(|style, _, _, _| style.border_t_2().border_color(rgb(palette::ACCENT)))
                    .on_drop(cx.listener(move |this, dragged: &DraggedItem, window, cx| {
                        this.drop_into(dragged.item, target_parent, Some(target_id), window, cx);
                    })),
            );
        }

        // Context menu.
        el.context_menu(move |menu: PopupMenu, _window, _cx| match item {
            Item::Folder(id) => menu
                .item(menu_item("New Request", Some(Icon::new(AppIcon::FilePlus)), &weak, move |this, w, cx| {
                    this.new_request_in(Some(id), w, cx)
                }).action(Box::new(NewRequest)))
                .item(menu_item("New Folder", Some(Icon::new(AppIcon::FolderPlus)), &weak, move |this, w, cx| {
                    this.new_folder_in(Some(id), w, cx)
                }).action(Box::new(NewFolder)))
                .separator()
                .item(menu_item("Settings…", Some(Icon::new(IconName::Settings)), &weak, move |this, _, cx| {
                    this.selected = Some(item);
                    cx.emit(SidebarEvent::Open { item, focus_url: false, preview: false });
                }))
                .item(menu_item("Rename", Some(Icon::new(AppIcon::Pencil)), &weak, move |this, w, cx| {
                    this.start_rename(item, w, cx)
                }).action(Box::new(RenameItem)))
                .item(menu_item("Duplicate", Some(Icon::new(IconName::Copy)), &weak, move |this, w, cx| {
                    this.duplicate(item, w, cx)
                }).action(Box::new(DuplicateItem)))
                .separator()
                .item(menu_item("Delete", Some(Icon::new(AppIcon::Trash)), &weak, move |this, w, cx| {
                    this.delete(item, w, cx)
                }).action(Box::new(DeleteItem)).danger()),
            Item::Request(id) => menu
                .item(menu_item("Open", Some(Icon::new(IconName::ExternalLink)), &weak, move |this, _, cx| {
                    this.selected = Some(item);
                    cx.emit(SidebarEvent::Open { item, focus_url: false, preview: false });
                }))
                .item(menu_item("Rename", Some(Icon::new(AppIcon::Pencil)), &weak, move |this, w, cx| {
                    this.start_rename(item, w, cx)
                }).action(Box::new(RenameItem)))
                .item(menu_item("Duplicate", Some(Icon::new(IconName::Copy)), &weak, move |this, w, cx| {
                    this.duplicate(item, w, cx)
                }).action(Box::new(DuplicateItem)))
                .item(menu_item("Copy as cURL", Some(Icon::new(AppIcon::Terminal)), &weak, move |this, w, cx| {
                    this.copy_as_curl(id, w, cx)
                }))
                .separator()
                .item(menu_item("Delete", Some(Icon::new(AppIcon::Trash)), &weak, move |this, w, cx| {
                    this.delete(item, w, cx)
                }).action(Box::new(DeleteItem)).danger()),
        })
        .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        h_flex()
            .h(px(32.))
            .flex_none()
            .pl(px(12.))
            .pr(px(6.))
            .justify_between()
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(palette::MUTED))
                    .child("REQUESTS"),
            )
            .child(
                h_flex()
                    .gap(px(2.))
                    .child(
                        Button::new("sb-new-request")
                            .icon(Icon::new(AppIcon::FilePlus))
                            .ghost()
                            .small()
                            .tooltip("New Request (⌘N)")
                            .on_click(cx.listener(|this, _, w, cx| this.new_request(w, cx))),
                    )
                    .child(
                        Button::new("sb-new-folder")
                            .icon(Icon::new(AppIcon::FolderPlus))
                            .ghost()
                            .small()
                            .tooltip("New Folder (⇧⌘N)")
                            .on_click(cx.listener(|this, _, w, cx| this.new_folder(w, cx))),
                    )
                    .child(
                        Button::new("sb-import")
                            .icon(Icon::new(AppIcon::Import))
                            .ghost()
                            .small()
                            .tooltip("Import")
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                menu.item(
                                    menu_item("Import cURL…", Some(Icon::new(AppIcon::Terminal)), &weak, |this, w, cx| {
                                        this.import_curl(w, cx)
                                    })
                                    .action(Box::new(ImportCurl)),
                                )
                                .item(
                                    menu_item("Import OpenAPI…", Some(Icon::new(IconName::File)), &weak, |this, w, cx| {
                                        this.import_openapi(w, cx)
                                    })
                                    .action(Box::new(ImportOpenApi)),
                                )
                            }),
                    ),
            )
    }
}

impl Render for Sidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let rows: Vec<AnyElement> = self.rows.iter().map(|row| self.render_row(row, cx)).collect();
        let empty = rows.is_empty();
        let filtering = !self.filter_text.is_empty();
        let tree = self.tree.clone();

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(self.render_header(cx))
            .child(
                div().px(px(8.)).pb(px(6.)).flex_none().child(
                    Input::new(&self.filter)
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).size(px(13.)).text_color(rgb(palette::PLACEHOLDER))),
                ),
            )
            .child(
                v_flex()
                    .id("sidebar-tree")
                    .track_scroll(&self.tree_scroll)
                    .key_context("Sidebar")
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.move_selection(-1, cx)))
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_selection(1, cx)))
                    .on_action(cx.listener(|this, _: &OpenSelected, _, cx| this.open_selected(cx)))
                    .on_action(cx.listener(|this, _: &CollapseSelected, _, cx| this.set_selected_expanded(false, cx)))
                    .on_action(cx.listener(|this, _: &ExpandSelected, _, cx| this.set_selected_expanded(true, cx)))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pb(px(24.))
                    .children(rows)
                    .when(empty, |el| {
                        el.child(
                            div()
                                .px(px(12.))
                                .py(px(8.))
                                .text_size(px(14.))
                                .text_color(rgb(palette::PLACEHOLDER))
                                .child(if filtering { "No matches" } else { "No requests yet" }),
                        )
                    })
                    // Empty space: drop to move to the root, right-click for new items.
                    .can_drop(move |any, _, _| {
                        any.downcast_ref::<DraggedItem>().is_some_and(|d| Self::can_move(&tree, d.item, None))
                    })
                    .on_drop(cx.listener(|this, dragged: &DraggedItem, window, cx| {
                        this.drop_into(dragged.item, None, None, window, cx);
                    }))
                    .overflow_y_scrollbar()
                    .context_menu(move |menu: PopupMenu, _, _| {
                        menu.item(menu_item("New Request", Some(Icon::new(AppIcon::FilePlus)), &weak, |this, w, cx| {
                            this.new_request_in(None, w, cx)
                        }))
                        .item(menu_item("New Folder", Some(Icon::new(AppIcon::FolderPlus)), &weak, |this, w, cx| {
                            this.new_folder_in(None, w, cx)
                        }))
                        .separator()
                        .item(menu_item("Import OpenAPI…", Some(Icon::new(IconName::File)), &weak, |this, w, cx| {
                            this.import_openapi(w, cx)
                        }))
                        .item(menu_item("Import cURL…", Some(Icon::new(AppIcon::Import)), &weak, |this, w, cx| {
                            this.import_curl(w, cx)
                        }))
                    }),
            )
    }
}

/// Depth-first row builder: folders first, then requests, both in sort order.
fn push_rows(
    tree: &Tree,
    parent: Option<Id>,
    depth: usize,
    rows: &mut Vec<Row>,
    show_folder: &dyn Fn(&slopman_core::Folder) -> bool,
    is_expanded: &dyn Fn(&slopman_core::Folder) -> bool,
    show_request: &dyn Fn(&slopman_core::RequestSummary) -> bool,
) {
    for folder in tree.child_folders(parent) {
        if !show_folder(folder) {
            continue;
        }
        let expanded = is_expanded(folder);
        rows.push(Row {
            item: Item::Folder(folder.id),
            depth,
            name: folder.name.clone().into(),
            method: None,
            expanded,
        });
        if expanded {
            push_rows(tree, Some(folder.id), depth + 1, rows, show_folder, is_expanded, show_request);
        }
    }
    for req in tree.child_requests(parent) {
        if !show_request(req) {
            continue;
        }
        rows.push(Row {
            item: Item::Request(req.id),
            depth,
            name: if req.name.is_empty() { "Untitled".into() } else { req.name.clone().into() },
            method: Some(req.method),
            expanded: false,
        });
    }
}

/// Small fixed-width mono method label (GET / POST / DEL ...).
pub fn method_label(method: Method, cx: &App) -> Div {
    div()
        .w(px(34.))
        .flex_none()
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(method_color(method))
        .child(method_short(method))
}

fn menu_item(
    label: &'static str,
    icon: Option<Icon>,
    weak: &WeakEntity<Sidebar>,
    f: impl Fn(&mut Sidebar, &mut Window, &mut Context<Sidebar>) + 'static,
) -> PopupMenuItem {
    let weak = weak.clone();
    let item = PopupMenuItem::new(label).on_click(move |_, window, cx| {
        weak.update(cx, |this, cx| f(this, window, cx)).ok();
    });
    match icon {
        Some(icon) => item.icon(icon),
        None => item,
    }
}

fn notify_error(window: &mut Window, cx: &mut App, message: String) {
    window.push_notification(Notification::error(message), cx);
}

/// A readable default name for an imported request: last path segment or host.
fn name_from_url(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let mut parts = rest.split('/').filter(|s| !s.is_empty());
    let host = parts.next().unwrap_or("");
    let last = parts.next_back();
    match last {
        Some(seg) => seg.to_string(),
        None if !host.is_empty() => host.to_string(),
        None => "Imported Request".to_string(),
    }
}
