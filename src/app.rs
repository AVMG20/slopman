//! App shell: title bar, sidebar, tab bar, active view, status bar, quick open. OWNER: shell agent.
use crate::actions::*;
use crate::folder_view::{FolderView, FolderViewEvent};
use crate::palette::{PaletteEvent, QuickOpenView};
use crate::request_view::{RequestView, RequestViewEvent, SendRequest};
use crate::sidebar::{Sidebar, SidebarEvent, method_label};
use crate::state::{self, Item};
use crate::theme::palette;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, TitleBar, WindowExt as _, h_flex, v_flex};

const SIDEBAR_DEFAULT: f32 = 260.;
const SIDEBAR_MIN: f32 = 180.;
const SIDEBAR_MAX: f32 = 560.;
const TAB_BAR_H: Pixels = px(38.);

const KEY_TABS: &str = "open_tabs";
const KEY_PREVIEW: &str = "preview_tab";
const KEY_ACTIVE: &str = "active_tab";
const KEY_SIDEBAR_W: &str = "sidebar_width";
const KEY_SIDEBAR_VISIBLE: &str = "sidebar_visible";

/// The single app view, reachable from global action handlers.
struct Shell(WeakEntity<SlopApp>);
impl Global for Shell {}

/// Rebuild the open tab of a folder that was changed outside its view (e.g. a variable edited
/// from a request's URL).
pub fn reload_folder_tab(id: slopman_core::Id, window: &mut Window, cx: &mut App) {
    let Some(shell) = cx.try_global::<Shell>().and_then(|s| s.0.upgrade()) else { return };
    shell.update(cx, |this, cx| this.reload_items(&[Item::Folder(id)], window, cx));
}

pub fn init(cx: &mut App) {
    route::<NewRequest>(cx, |this, w, cx| this.sidebar.update(cx, |s, cx| s.new_request(w, cx)));
    route::<NewFolder>(cx, |this, w, cx| this.sidebar.update(cx, |s, cx| s.new_folder(w, cx)));
    route::<ImportCurl>(cx, |this, w, cx| this.sidebar.update(cx, |s, cx| s.import_curl(w, cx)));
    route::<ImportOpenApi>(cx, |this, w, cx| this.sidebar.update(cx, |s, cx| s.import_openapi(w, cx)));
    route::<CloseTab>(cx, |this, w, cx| {
        if let Some(ix) = this.active {
            this.close_tab(ix, w, cx);
        }
    });
    route::<RenameItem>(cx, |this, w, cx| {
        if this.sidebar_visible {
            this.sidebar.update(cx, |s, cx| s.rename_selected(w, cx));
        }
    });
    route::<DuplicateItem>(cx, |this, w, cx| this.sidebar.update(cx, |s, cx| s.duplicate_selected(w, cx)));
    route::<DeleteItem>(cx, |this, w, cx| this.sidebar.update(cx, |s, cx| s.delete_selected(w, cx)));
    route::<SendRequest>(cx, |this, w, cx| {
        if let Some(TabView::Request(v)) = this.active.and_then(|ix| this.tabs.get(ix)).map(|t| &t.view) {
            v.update(cx, |req, cx| req.send(w, cx));
        }
    });
    route::<ToggleSidebar>(cx, |this, _, cx| this.toggle_sidebar(cx));
    route::<NextTab>(cx, |this, w, cx| this.cycle_tab(1, w, cx));
    route::<PrevTab>(cx, |this, w, cx| this.cycle_tab(-1, w, cx));
    route_with_quick_open::<QuickOpen>(cx, |this, w, cx| this.toggle_quick_open(w, cx));
    route::<SelectTab1>(cx, |this, w, cx| this.select_tab(0, w, cx));
    route::<SelectTab2>(cx, |this, w, cx| this.select_tab(1, w, cx));
    route::<SelectTab3>(cx, |this, w, cx| this.select_tab(2, w, cx));
    route::<SelectTab4>(cx, |this, w, cx| this.select_tab(3, w, cx));
    route::<SelectTab5>(cx, |this, w, cx| this.select_tab(4, w, cx));
    route::<SelectTab6>(cx, |this, w, cx| this.select_tab(5, w, cx));
    route::<SelectTab7>(cx, |this, w, cx| this.select_tab(6, w, cx));
    route::<SelectTab8>(cx, |this, w, cx| this.select_tab(7, w, cx));
    route::<SelectTab9>(cx, |this, w, cx| this.select_last_tab(w, cx));
}

/// Registers a global handler for `A` that runs `f` on the app view. Global handlers fire
/// regardless of which element has focus (or none); the work is deferred until the window is free.
/// Suppressed while a dialog or the Quick Open overlay is open.
fn route<A: Action>(cx: &mut App, f: fn(&mut SlopApp, &mut Window, &mut Context<SlopApp>)) {
    route_inner::<A>(cx, false, f);
}

fn route_with_quick_open<A: Action>(cx: &mut App, f: fn(&mut SlopApp, &mut Window, &mut Context<SlopApp>)) {
    route_inner::<A>(cx, true, f);
}

fn route_inner<A: Action>(
    cx: &mut App,
    allow_quick_open: bool,
    f: fn(&mut SlopApp, &mut Window, &mut Context<SlopApp>),
) {
    cx.on_action(move |_: &A, cx: &mut App| {
        cx.defer(move |cx| {
            let Some(shell) = cx.try_global::<Shell>().and_then(|s| s.0.upgrade()) else { return };
            let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else { return };
            handle
                .update(cx, |_, window, cx| {
                    if window.has_active_dialog(cx) {
                        return;
                    }
                    shell.update(cx, |this, cx| {
                        if !allow_quick_open && this.quick_open.is_some() {
                            return;
                        }
                        f(this, window, cx);
                    });
                })
                .ok();
        });
    });
}

enum TabView {
    Request(Entity<RequestView>),
    Folder(Entity<FolderView>),
}

impl TabView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            TabView::Request(v) => v.focus_handle(cx),
            TabView::Folder(v) => v.focus_handle(cx),
        }
    }

    fn element(&self) -> AnyElement {
        match self {
            TabView::Request(v) => v.clone().into_any_element(),
            TabView::Folder(v) => v.clone().into_any_element(),
        }
    }

    fn flush(&self, cx: &mut App) {
        match self {
            TabView::Request(v) => v.update(cx, |v, cx| v.flush(cx)),
            TabView::Folder(v) => v.update(cx, |v, cx| v.flush(cx)),
        }
    }
}

struct Tab {
    item: Item,
    view: TabView,
    /// Opened by browsing and not touched yet: shown in italics and replaced by the next preview.
    preview: bool,
    _subscription: Subscription,
}

/// Drag payload for the sidebar resize handle.
#[derive(Clone)]
struct SidebarResize;

/// Drag payload for reordering tabs.
#[derive(Clone)]
struct DraggedTab {
    ix: usize,
    name: SharedString,
    method: Option<slopman_core::Method>,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .h(px(28.))
            .px_3()
            .gap_2()
            .rounded(px(4.))
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .text_size(px(13.5))
            .text_color(theme.foreground)
            .map(|el| match self.method {
                Some(m) => el.child(method_label(m, cx).w_auto()),
                None => el.child(Icon::new(IconName::Folder).size(px(13.)).text_color(rgb(palette::MUTED))),
            })
            .child(self.name.clone())
    }
}

#[derive(Clone, Copy)]
enum CloseMany {
    Others,
    Left,
    Right,
    All,
}

pub struct SlopApp {
    sidebar: Entity<Sidebar>,
    tabs: Vec<Tab>,
    active: Option<usize>,
    sidebar_visible: bool,
    sidebar_width: Pixels,
    quick_open: Option<(Entity<QuickOpenView>, Subscription)>,
    focus_handle: FocusHandle,
    tab_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl SlopApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(Shell(cx.entity().downgrade()));
        let sidebar = cx.new(|cx| Sidebar::new(window, cx));
        let sub = cx.subscribe_in(&sidebar, window, Self::on_sidebar_event);

        let sidebar_width = state::setting(cx, KEY_SIDEBAR_W)
            .and_then(|v| v.parse::<f32>().ok())
            .map(|w| w.clamp(SIDEBAR_MIN, SIDEBAR_MAX))
            .unwrap_or(SIDEBAR_DEFAULT);
        let sidebar_visible = state::setting(cx, KEY_SIDEBAR_VISIBLE).is_none_or(|v| v != "0");

        let quit_sub = cx.on_app_quit(|this, cx| {
            this.flush_all(cx);
            async {}
        });
        let focus_handle = cx.focus_handle();
        let mut this = Self {
            sidebar,
            tabs: Vec::new(),
            active: None,
            sidebar_visible,
            sidebar_width: px(sidebar_width),
            quick_open: None,
            focus_handle,
            tab_scroll: ScrollHandle::new(),
            _subscriptions: vec![sub, quit_sub],
        };
        this.restore_tabs(window, cx);
        this
    }

    // ---------------------------------------------------------------- tabs

    fn restore_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tree = self.sidebar.read(cx).tree();
        let items: Vec<Item> = state::setting(cx, KEY_TABS)
            .unwrap_or_default()
            .split(',')
            .filter_map(Item::decode)
            .filter(|item| tree.contains(*item))
            .collect();
        let active = state::setting(cx, KEY_ACTIVE).and_then(|s| Item::decode(&s));
        let preview = state::setting(cx, KEY_PREVIEW).and_then(|s| Item::decode(&s));
        for item in items {
            if self.tabs.iter().all(|t| t.item != item) {
                let mut tab = self.build_tab(item, window, cx);
                tab.preview = preview == Some(item);
                self.tabs.push(tab);
            }
        }
        let active_ix = active
            .and_then(|a| self.tabs.iter().position(|t| t.item == a))
            .or(if self.tabs.is_empty() { None } else { Some(0) });
        match active_ix {
            Some(ix) => self.activate(ix, window, cx),
            None => {
                self.focus_handle.focus(window, cx);
                self.sync_active(window, cx);
            }
        }
    }

    fn save_tabs(&self, cx: &App) {
        let tabs = self.tabs.iter().map(|t| t.item.encode()).collect::<Vec<_>>().join(",");
        state::set_setting(cx, KEY_TABS, &tabs);
        let active = self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.item.encode()).unwrap_or_default();
        state::set_setting(cx, KEY_ACTIVE, &active);
        let preview = self.tabs.iter().find(|t| t.preview).map(|t| t.item.encode()).unwrap_or_default();
        state::set_setting(cx, KEY_PREVIEW, &preview);
    }

    fn build_tab(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) -> Tab {
        match item {
            Item::Request(id) => {
                let view = cx.new(|cx| RequestView::new(id, window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, event, _window, cx| match event {
                    RequestViewEvent::Changed => this.sidebar.update(cx, |s, cx| s.reload(cx)),
                    RequestViewEvent::Edited => this.pin_item(item, cx),
                });
                Tab { item, view: TabView::Request(view), preview: false, _subscription: sub }
            }
            Item::Folder(id) => {
                let view = cx.new(|cx| FolderView::new(id, window, cx));
                let sub = cx.subscribe_in(&view, window, move |this, _, event, _window, cx| match event {
                    FolderViewEvent::Changed => this.sidebar.update(cx, |s, cx| s.reload(cx)),
                    FolderViewEvent::Edited => this.pin_item(item, cx),
                });
                Tab { item, view: TabView::Folder(view), preview: false, _subscription: sub }
            }
        }
    }

    /// Opens `item` in a tab (or activates its existing tab). With `preview` the tab replaces the
    /// current preview tab instead of adding one, until it is edited or double-clicked.
    pub fn open_item(&mut self, item: Item, focus_url: bool, preview: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ix = match self.tabs.iter().position(|t| t.item == item) {
            Some(ix) => {
                if !preview {
                    self.tabs[ix].preview = false;
                }
                ix
            }
            None => {
                let mut tab = self.build_tab(item, window, cx);
                tab.preview = preview;
                match self.tabs.iter().position(|t| t.preview) {
                    Some(ix) if preview => {
                        self.tabs[ix] = tab;
                        ix
                    }
                    _ => {
                        let ix = self.active.map(|a| a + 1).unwrap_or(self.tabs.len()).min(self.tabs.len());
                        self.tabs.insert(ix, tab);
                        ix
                    }
                }
            }
        };
        let keep_sidebar_focus = !focus_url && preview && self.sidebar.read(cx).is_focused(window);
        self.activate_tab(ix, !keep_sidebar_focus, window, cx);
        if let (true, TabView::Request(view)) = (focus_url, &self.tabs[ix].view) {
            view.update(cx, |v, cx| v.focus_url(window, cx));
        }
    }

    /// Turns the preview tab showing `item` into a permanent tab.
    fn pin_item(&mut self, item: Item, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.item == item && t.preview) {
            tab.preview = false;
            self.save_tabs(cx);
            cx.notify();
        }
    }

    fn flush_all(&self, cx: &mut App) {
        for tab in &self.tabs {
            tab.view.flush(cx);
        }
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab(ix, true, window, cx);
    }

    fn activate_tab(&mut self, ix: usize, focus_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        if let Some(prev) = self.active.and_then(|p| self.tabs.get(p)) {
            prev.view.flush(cx);
        }
        self.active = Some(ix);
        if focus_tab {
            let handle = self.tabs[ix].view.focus_handle(cx);
            handle.focus(window, cx);
        }
        self.tab_scroll.scroll_to_item(ix);
        self.sync_active(window, cx);
        self.save_tabs(cx);
        cx.notify();
    }

    /// Pushes the active item to the sidebar highlight and the window title.
    fn sync_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::var_input::dismiss_var_tip(cx);
        let item = self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.item);
        self.sidebar.update(cx, |s, cx| s.set_active(item, cx));
        let tree = self.sidebar.read(cx).tree();
        let title = match item.and_then(|i| tree.label(i)) {
            Some((name, _)) => format!("{name} — slopman"),
            None => "slopman".to_string(),
        };
        window.set_window_title(&title);
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        self.after_tabs_removed(Some(ix), window, cx);
    }

    /// Move the tab at `from` to position `to` (in the list after removal), keeping the active tab.
    fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || from == to {
            return;
        }
        let active_item = self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.item);
        let tab = self.tabs.remove(from);
        let to = to.min(self.tabs.len());
        self.tabs.insert(to, tab);
        self.active = active_item.and_then(|a| self.tabs.iter().position(|t| t.item == a));
        self.save_tabs(cx);
        cx.notify();
    }

    fn close_many(&mut self, ix: usize, which: CloseMany, window: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<Item> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| match which {
                CloseMany::Others => *i != ix,
                CloseMany::Left => *i < ix,
                CloseMany::Right => *i > ix,
                CloseMany::All => true,
            })
            .map(|(_, t)| t.item)
            .collect();
        if matches!(which, CloseMany::All) {
            self.tabs.clear();
            self.after_tabs_removed(None, window, cx);
        } else {
            // Keep the clicked tab in front when the active one goes away.
            if self.active.is_some_and(|a| items.contains(&self.tabs[a].item)) {
                self.active = Some(ix);
            }
            self.close_items(&items, window, cx);
        }
    }

    fn close_items(&mut self, items: &[Item], window: &mut Window, cx: &mut Context<Self>) {
        let active_item = self.active.and_then(|ix| self.tabs.get(ix)).map(|t| t.item);
        let before = self.tabs.len();
        let active_ix = self.active;
        self.tabs.retain(|t| !items.contains(&t.item));
        if self.tabs.len() == before {
            return;
        }
        match active_item.and_then(|a| self.tabs.iter().position(|t| t.item == a)) {
            Some(ix) => {
                self.active = Some(ix);
                self.sync_active(window, cx);
                self.save_tabs(cx);
                cx.notify();
            }
            None => self.after_tabs_removed(active_ix, window, cx),
        }
    }

    fn after_tabs_removed(&mut self, prev_active: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            self.active = None;
            self.focus_handle.focus(window, cx);
            self.sync_active(window, cx);
            self.save_tabs(cx);
            cx.notify();
        } else {
            let ix = prev_active.unwrap_or(0).min(self.tabs.len() - 1);
            self.activate(ix, window, cx);
        }
    }

    /// Recreates the views of these items (they changed underneath, e.g. renamed or moved).
    fn reload_items(&mut self, items: &[Item], window: &mut Window, cx: &mut Context<Self>) {
        let mut active_rebuilt = false;
        let mut any = false;
        for ix in 0..self.tabs.len() {
            let item = self.tabs[ix].item;
            if items.contains(&item) {
                let preview = self.tabs[ix].preview;
                self.tabs[ix].view.flush(cx);
                self.tabs[ix] = self.build_tab(item, window, cx);
                self.tabs[ix].preview = preview;
                any = true;
                active_rebuilt |= self.active == Some(ix);
            }
        }
        if let (true, Some(ix)) = (active_rebuilt, self.active) {
            let handle = self.tabs[ix].view.focus_handle(cx);
            handle.focus(window, cx);
        }
        if any {
            self.sync_active(window, cx);
            cx.notify();
        }
    }

    fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let len = self.tabs.len() as isize;
        let cur = self.active.unwrap_or(0) as isize;
        self.activate((cur + delta).rem_euclid(len) as usize, window, cx);
    }

    fn select_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(ix, window, cx);
    }

    fn select_last_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate(self.tabs.len() - 1, window, cx);
        }
    }

    // ---------------------------------------------------------------- sidebar

    fn on_sidebar_event(&mut self, _: &Entity<Sidebar>, event: &SidebarEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SidebarEvent::Open { item, focus_url, preview } => self.open_item(*item, *focus_url, *preview, window, cx),
            SidebarEvent::Removed(items) => self.close_items(items, window, cx),
            SidebarEvent::Modified(items) => self.reload_items(items, window, cx),
            SidebarEvent::TreeChanged => {
                // Labels may have changed; keep the window title in sync.
                let tree = self.sidebar.read(cx).tree();
                if let Some((name, _)) = self.active.and_then(|ix| self.tabs.get(ix)).and_then(|t| tree.label(t.item)) {
                    window.set_window_title(&format!("{name} — slopman"));
                }
                cx.notify();
            }
        }
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        state::set_setting(cx, KEY_SIDEBAR_VISIBLE, if self.sidebar_visible { "1" } else { "0" });
        cx.notify();
    }

    fn resize_sidebar(&mut self, event: &DragMoveEvent<SidebarResize>, _window: &mut Window, cx: &mut Context<Self>) {
        let width = (event.event.position.x - event.bounds.left()).clamp(px(SIDEBAR_MIN), px(SIDEBAR_MAX));
        if width != self.sidebar_width {
            self.sidebar_width = width;
            cx.notify();
        }
    }

    fn save_sidebar_width(&mut self, cx: &mut Context<Self>) {
        state::set_setting(cx, KEY_SIDEBAR_W, &format!("{}", f32::from(self.sidebar_width).round()));
    }

    // ---------------------------------------------------------------- quick open

    fn toggle_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::var_input::dismiss_var_tip(cx);
        if self.quick_open.is_some() {
            self.dismiss_quick_open(window, cx);
            return;
        }
        let tree = self.sidebar.read(cx).tree();
        let view = cx.new(|cx| QuickOpenView::new(tree, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, event: &PaletteEvent, window, cx| match event {
            PaletteEvent::Confirm(item) => {
                let item = *item;
                this.quick_open = None;
                this.sidebar.update(cx, |s, cx| s.reveal(item, cx));
                this.open_item(item, false, true, window, cx);
                cx.notify();
            }
            PaletteEvent::Dismiss => this.dismiss_quick_open(window, cx),
        });
        self.quick_open = Some((view, sub));
        cx.notify();
    }

    fn dismiss_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_open.take().is_some() {
            match self.active.and_then(|ix| self.tabs.get(ix)) {
                Some(tab) => tab.view.focus_handle(cx).focus(window, cx),
                None => self.focus_handle.focus(window, cx),
            }
            cx.notify();
        }
    }

    // ---------------------------------------------------------------- render

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let tree = self.sidebar.read(cx).tree();
        let subtitle = self
            .active
            .and_then(|ix| self.tabs.get(ix))
            .and_then(|t| match t.item {
                Item::Request(id) => tree.request(id).map(|r| tree.folder_breadcrumb(r.folder_id)),
                Item::Folder(id) => tree.folder(id).map(|f| tree.folder_breadcrumb(f.parent_id)),
            })
            .filter(|s| !s.is_empty());
        TitleBar::new()
            .bg(theme.title_bar)
            .border_color(theme.title_bar_border)
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        Button::new("toggle-sidebar")
                            .icon(Icon::new(if self.sidebar_visible { IconName::PanelLeftClose } else { IconName::PanelLeftOpen }))
                            .ghost()
                            .small()
                            .tooltip("Toggle Sidebar (⌘B)")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(palette::MUTED))
                            .child("slopman"),
                    )
                    .when_some(subtitle, |el, s| {
                        el.child(div().text_size(px(14.)).text_color(rgb(palette::PLACEHOLDER)).child(format!("/  {s}")))
                    }),
            )
            .child(div())
    }

    fn render_tab(&self, ix: usize, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let active = self.active == Some(ix);
        let tree = self.sidebar.read(cx).tree();
        let (name, method) = tree.label(tab.item).unwrap_or_else(|| ("…".into(), None));
        let name = if name.is_empty() { "Untitled".to_string() } else { name };
        let name_shared: SharedString = name.clone().into();
        let weak = cx.entity().downgrade();
        let group: SharedString = format!("tab-{ix}").into();
        let theme = cx.theme();
        let close = div()
            .id(("tab-close", ix))
            .flex_none()
            .size(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(3.))
            .when(!active, |el| el.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)))
            .hover(|s| s.bg(rgb(palette::SELECTED)))
            .child(Icon::new(IconName::Close).size(px(12.)).text_color(rgb(palette::MUTED)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.close_tab(ix, window, cx);
            }));

        h_flex()
            .id(("tab", ix))
            .group(group)
            .h_full()
            .flex_none()
            .pl(px(14.))
            .pr(px(6.))
            .gap(px(6.))
            .border_r_1()
            .border_color(theme.border)
            .text_size(px(13.5))
            .map(|el| {
                if active {
                    el.bg(theme.background).text_color(theme.foreground)
                } else {
                    el.border_b_1().text_color(rgb(palette::MUTED)).hover(|s| s.text_color(rgb(palette::TEXT)))
                }
            })
            .map(|el| match (tab.item, method) {
                (Item::Request(_), Some(m)) => el.child(method_label(m, cx).w_auto()),
                _ => el.child(Icon::new(IconName::Folder).size(px(13.)).text_color(rgb(palette::MUTED))),
            })
            .child(div().max_w(px(180.)).truncate().when(tab.preview, |el| el.italic()).child(name))
            .child(close)
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                if ev.click_count() == 2
                    && let Some(tab) = this.tabs.get_mut(ix)
                    && tab.preview
                {
                    tab.preview = false;
                    this.save_tabs(cx);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    if ev.modifiers.shift {
                        this.close_tab(ix, window, cx);
                    } else if this.active != Some(ix) {
                        this.activate(ix, window, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close_tab(ix, window, cx)),
            )
            .on_drag(DraggedTab { ix, name: name_shared, method }, |tab, _, _, cx| cx.new(|_| tab.clone()))
            .drag_over::<DraggedTab>(move |style, dragged, _, cx| {
                if dragged.ix == ix {
                    style
                } else if dragged.ix > ix {
                    style.border_l_2().border_color(cx.theme().ring)
                } else {
                    style.border_r_2().border_color(cx.theme().ring)
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| this.move_tab(dragged.ix, ix, cx)))
            .context_menu(move |menu: PopupMenu, _, _| {
                let item = |label: &'static str, f: fn(&mut SlopApp, usize, &mut Window, &mut Context<SlopApp>)| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| f(this, ix, window, cx)).ok();
                    })
                };
                menu.item(item("Close", |this, ix, w, cx| this.close_tab(ix, w, cx)).action(Box::new(CloseTab)))
                    .item(item("Close Others", |this, ix, w, cx| this.close_many(ix, CloseMany::Others, w, cx)))
                    .item(item("Close to the Left", |this, ix, w, cx| this.close_many(ix, CloseMany::Left, w, cx)))
                    .item(item("Close to the Right", |this, ix, w, cx| this.close_many(ix, CloseMany::Right, w, cx)))
                    .separator()
                    .item(item("Close All", |this, ix, w, cx| this.close_many(ix, CloseMany::All, w, cx)))
            })
            .into_any_element()
    }

    fn render_tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs: Vec<AnyElement> = self.tabs.iter().enumerate().map(|(ix, t)| self.render_tab(ix, t, cx)).collect();
        let theme = cx.theme();
        h_flex()
            .h(TAB_BAR_H)
            .flex_none()
            .w_full()
            .bg(theme.tab_bar)
            .child(
                h_flex()
                    .id("tabs")
                    .h_full()
                    .min_w_0()
                    .flex_shrink(1.)
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(tabs),
            )
            .child(
                div()
                    .id("tab-bar-empty")
                    .flex_1()
                    .h_full()
                    .border_b_1()
                    .border_color(theme.border)
                    .drag_over::<DraggedTab>(|style, _, _, cx| style.border_l_2().border_color(cx.theme().ring))
                    .on_drop(cx.listener(|this, dragged: &DraggedTab, _, cx| {
                        let last = this.tabs.len().saturating_sub(1);
                        this.move_tab(dragged.ix, last, cx)
                    }))
                    .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                        if ev.click_count() == 2 {
                            this.sidebar.update(cx, |s, cx| s.new_request(window, cx));
                        }
                    })),
            )
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let row = |id: &'static str, label: &'static str, keys: &'static str, action: Box<dyn Action>| {
            h_flex()
                .id(id)
                .w(px(300.))
                .h(px(30.))
                .px(px(10.))
                .rounded(px(4.))
                .justify_between()
                .text_size(px(14.))
                .text_color(rgb(palette::MUTED))
                .hover(|s| s.bg(rgb(palette::ELEVATED)).text_color(rgb(palette::TEXT)))
                .child(label)
                .child(div().text_color(rgb(palette::PLACEHOLDER)).child(keys))
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };
        let tree = self.sidebar.read(cx).tree();
        let hint = if tree.requests.is_empty() { "Create your first request" } else { "Open a request from the sidebar" };
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .child(
                div()
                    .mb(px(4.))
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(palette::PLACEHOLDER))
                    .child("slopman"),
            )
            .child(div().mb(px(18.)).text_size(px(14.)).text_color(rgb(palette::PLACEHOLDER)).child(hint))
            .child(row("e-new", "New Request", "⌘N", Box::new(NewRequest)))
            .child(row("e-folder", "New Folder", "⇧⌘N", Box::new(NewFolder)))
            .child(row("e-import", "Import cURL", "⇧⌘I", Box::new(ImportCurl)))
            .child(row("e-open", "Quick Open", "⌘P", Box::new(QuickOpen)))
            .child(row("e-sidebar", "Toggle Sidebar", "⌘B", Box::new(ToggleSidebar)))
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tree = self.sidebar.read(cx).tree();
        let theme = cx.theme();
        let counts = format!(
            "{} request{} · {} folder{}",
            tree.requests.len(),
            if tree.requests.len() == 1 { "" } else { "s" },
            tree.folders.len(),
            if tree.folders.len() == 1 { "" } else { "s" },
        );
        h_flex()
            .h(px(26.))
            .flex_none()
            .px(px(12.))
            .justify_between()
            .bg(theme.status_bar)
            .border_t_1()
            .border_color(theme.status_bar_border)
            .text_size(px(14.))
            .text_color(rgb(palette::PLACEHOLDER))
            .child(counts)
            .child(div().truncate().child(db_path_label()))
    }
}

fn db_path_label() -> SharedString {
    static LABEL: std::sync::OnceLock<SharedString> = std::sync::OnceLock::new();
    LABEL
        .get_or_init(|| {
            let path = slopman_core::db::default_path().display().to_string();
            match std::env::var("HOME") {
                Ok(home) if path.starts_with(&home) => format!("~{}", &path[home.len()..]).into(),
                _ => path.into(),
            }
        })
        .clone()
}

impl Render for SlopApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let border = theme.border;
        let fg = theme.foreground;
        let content: AnyElement = match self.active.and_then(|ix| self.tabs.get(ix)) {
            Some(tab) => tab.view.element(),
            None => self.render_empty(cx).into_any_element(),
        };
        let sidebar = self.sidebar_visible.then(|| {
            div()
                .relative()
                .h_full()
                .w(self.sidebar_width)
                .flex_none()
                .border_r_1()
                .border_color(border)
                .child(self.sidebar.clone())
                .child(
                    div()
                        .id("sidebar-resize")
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(-3.))
                        .w(px(6.))
                        .cursor_col_resize()
                        .hover(|s| s.bg(rgba(0x4f8ff740)))
                        .on_drag(SidebarResize, |_, _, _, cx| cx.new(|_| EmptyView))
                        .on_click(cx.listener(|this, ev: &ClickEvent, _, cx| {
                            if ev.click_count() == 2 {
                                this.sidebar_width = px(SIDEBAR_DEFAULT);
                                this.save_sidebar_width(cx);
                                cx.notify();
                            }
                        })),
                )
        });

        v_flex()
            .id("slopman")
            .key_context("SlopApp")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(bg)
            .text_color(fg)
            .text_size(px(14.))
            .on_drag_move(cx.listener(Self::resize_sidebar))
            .on_drop(cx.listener(|this, _: &SidebarResize, _, cx| this.save_sidebar_width(cx)))
            .on_scroll(|_, _, cx| crate::var_input::dismiss_var_tip(cx))
            .child(self.render_title_bar(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .children(sidebar)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .when(!self.tabs.is_empty(), |el| el.child(self.render_tab_bar(cx)))
                            .child(div().flex_1().min_h_0().w_full().child(content)),
                    ),
            )
            .child(self.render_status_bar(cx))
            .child(crate::var_input::tip_view(cx))
            .when_some(self.quick_open.as_ref().map(|(v, _)| v.clone()), |el, view| {
                el.child(
                    deferred(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .flex()
                            .justify_center()
                            .pt(px(72.))
                            .child(view),
                    )
                    .with_priority(1),
                )
            })
    }
}
