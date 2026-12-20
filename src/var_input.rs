//! `{{variable}}` support for single-line inputs:
//! - every complete `{{name}}` renders as a pill (accent when defined, red when not),
//! - typing `{{` opens an autocomplete list of the variables in scope,
//! - hovering a pill shows its value,
//! - clicking a pill opens a small editor that changes the value in the folder that defines it
//!   (or adds it to the nearest folder when it is not defined yet).
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    ActiveTheme as _, IndexPath,
    input::{
        InlineToken, InlineTokenClickEvent, InlineTokenHoverEvent, Input, InputContent, InputEvent, InputState,
        InputToken,
    },
    list::{ListDelegate, ListItem, ListState},
};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use crate::theme::palette;

/// Saves a value edited from a pill: (name, new value).
pub type VarEditFn = Rc<dyn Fn(&str, &str, &mut Window, &mut App)>;

/// Variables visible to a view's inputs, shared by all of them.
#[derive(Default)]
pub struct Scope {
    /// (name, raw value); later entries win.
    pub vars: Vec<(String, String)>,
    /// (name, folder name) of the folder that defines each variable.
    pub sources: Vec<(String, String)>,
    /// Folder that a new variable is added to; None when there is none (top-level request).
    pub home: Option<String>,
    /// Saves an edited value; None disables click-to-edit.
    pub on_edit: Option<VarEditFn>,
}

impl Scope {
    fn defines(&self, name: &str) -> bool {
        self.vars.iter().any(|(k, _)| k == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.vars.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn source(&self, name: &str) -> Option<&str> {
        self.sources.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

pub type VarScope = Rc<RefCell<Scope>>;

pub fn new_scope() -> VarScope {
    Rc::new(RefCell::new(Scope::default()))
}

const DYNAMIC: [(&str, &str); 4] = [
    ("$uuid", "random UUID v4"),
    ("$timestamp", "unix seconds"),
    ("$isoTimestamp", "ISO 8601 time"),
    ("$randomInt", "random 0–999"),
];

pub fn init(cx: &mut App) {
    let tip = cx.new(|_| VarTip { tip: None, edit: None });
    cx.set_global(VarTipGlobal(tip));
}

/// The hover card overlay; render it once at the window root.
pub fn tip_view(cx: &App) -> Entity<VarTip> {
    cx.global::<VarTipGlobal>().0.clone()
}

/// Var behaviour attached to an existing `InputState`. Keep it alive as long as the input.
pub struct VarInput {
    state: Entity<InputState>,
    scope: VarScope,
    list: Entity<ListState<VarCompletion>>,
    _sub: Subscription,
}

impl VarInput {
    pub fn attach(state: &Entity<InputState>, scope: &VarScope, window: &mut Window, cx: &mut App) -> Self {
        let delegate = VarCompletion {
            input: state.downgrade(),
            scope: scope.clone(),
            items: Vec::new(),
            range: None,
            selected: None,
        };
        let list = cx.new(|cx| ListState::new(delegate, window, cx));
        let sub = {
            let scope = scope.clone();
            cx.subscribe(state, move |state, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    sync_tokens(&state, &scope, cx);
                }
            })
        };
        sync_tokens(state, scope, cx);
        Self { state: state.clone(), scope: scope.clone(), list, _sub: sub }
    }

    pub fn state(&self) -> &Entity<InputState> {
        &self.state
    }

    /// Re-color the pills after the scope changed.
    pub fn refresh(&self, cx: &mut App) {
        sync_tokens(&self.state, &self.scope, cx);
    }

    /// The styled input wrapped so Tab accepts the highlighted completion.
    pub fn render(&self, style: impl FnOnce(Input) -> Input) -> Div {
        let list = self.list.clone();
        div()
            .w_full()
            .capture_key_down(move |ev: &KeyDownEvent, window, cx| {
                let k = &ev.keystroke;
                if k.key != "tab" || k.modifiers.shift || k.modifiers.control || k.modifiers.platform {
                    return;
                }
                let accepted = list.update(cx, |list, cx| {
                    // Re-read the text around the cursor so a stale list never edits the wrong range.
                    let before: Vec<String> = list.delegate().items.iter().map(|(n, _)| n.clone()).collect();
                    let selected = list.selected_index();
                    list.delegate_mut().compute(cx);
                    let same = list.delegate().items.iter().map(|(n, _)| n).eq(before.iter());
                    let ix = if same { selected } else { None };
                    list.delegate_mut().accept(ix, window, cx)
                });
                if accepted {
                    cx.stop_propagation();
                }
            })
            .child(style(self.input()))
    }

    /// The input element with pills, hover card and autocomplete wired up.
    fn input(&self) -> Input {
        let scope = self.scope.clone();
        Input::new(&self.state)
            .list(&self.list)
            .token(|ctx, _, cx| {
                let defined = ctx.token().id().starts_with("d:");
                let color: Hsla = if defined { rgb(palette::ACCENT).into() } else { cx.theme().danger };
                InputToken::new(ctx)
                    .text_color(color)
                    .bg(color.opacity(if ctx.is_selected() { 0.32 } else { 0.14 }))
                    .border_color(color.opacity(0.35))
            })
            .on_token_click({
                let scope = scope.clone();
                move |ev: &InlineTokenClickEvent, window, cx| {
                    let name = ev.token().label().to_string();
                    let bounds = ev.bounds();
                    let tip = cx.global::<VarTipGlobal>().0.clone();
                    tip.update(cx, |t, cx| t.open_editor(name, bounds, &scope, window, cx));
                }
            })
            .on_token_hover(move |ev: &InlineTokenHoverEvent, _, cx| {
                let name = ev.token().label().to_string();
                let tip = cx.global::<VarTipGlobal>().0.clone();
                if ev.is_hovered() {
                    let info = describe(&name, &scope.borrow().vars);
                    let bounds = ev.bounds();
                    tip.update(cx, |t, cx| {
                        t.tip = Some(Tip { name, info, bounds });
                        cx.notify();
                    });
                } else {
                    tip.update(cx, |t, cx| {
                        if t.tip.as_ref().is_some_and(|t| t.name == name) {
                            t.tip = None;
                            cx.notify();
                        }
                    });
                }
            })
    }
}

/// `{{name}}` occurrences: (byte range including braces, trimmed name).
pub fn find_vars(text: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find("{{").map(|i| i + from) {
        let Some(close) = text[open + 2..].find("}}").map(|i| i + open + 2) else { break };
        let inner = &text[open + 2..close];
        if let Some(nested) = inner.rfind("{{") {
            // `{{a {{b}}` -> only the innermost pair is a variable.
            from = open + 2 + nested;
            continue;
        }
        let name = inner.trim();
        if !name.is_empty() && !name.contains('\n') {
            out.push((open..close + 2, name.to_string()));
        }
        from = close + 2;
    }
    out
}

fn sync_tokens(state: &Entity<InputState>, scope: &VarScope, cx: &mut App) {
    let (text, sel) = {
        let s = state.read(cx);
        (s.value(), s.selected_range())
    };
    let inside = |r: &Range<usize>, at: usize| r.start < at && at < r.end;
    let vars = scope.borrow();
    let mut content = InputContent::new(text.clone());
    for (range, name) in find_vars(&text) {
        if inside(&range, sel.start) || inside(&range, sel.end) {
            continue;
        }
        let defined = name.starts_with('$') || vars.defines(&name);
        let id = format!("{}{name}", if defined { "d:" } else { "u:" });
        let token = InlineToken::new(id, text[range.clone()].to_string()).with_label(name);
        if let Ok(next) = content.clone().with_token(range, token) {
            content = next;
        }
    }
    drop(vars);
    state.update(cx, |s, cx| {
        let _ = s.set_tokens(content, cx);
    });
}

enum Info {
    Value { raw: String, resolved: Option<String> },
    Dynamic(&'static str),
    Undefined,
}

fn describe(name: &str, vars: &[(String, String)]) -> Info {
    if let Some((_, desc)) = DYNAMIC.iter().find(|(n, _)| *n == name) {
        return Info::Dynamic(desc);
    }
    match vars.iter().rev().find(|(k, _)| k == name) {
        Some((_, raw)) => {
            let resolved = slopman_core::vars::substitute(raw, vars);
            Info::Value { resolved: (resolved != *raw).then_some(resolved), raw: raw.clone() }
        }
        None => Info::Undefined,
    }
}

// ------------------------------------------------------------------ hover card

struct Tip {
    name: String,
    info: Info,
    bounds: Bounds<Pixels>,
}

/// The open click-to-edit card.
struct Edit {
    name: String,
    bounds: Bounds<Pixels>,
    /// e.g. "Folder Example" or "New variable in folder Example".
    note: String,
    original: String,
    input: Entity<InputState>,
    on_edit: VarEditFn,
    _sub: Subscription,
}

pub struct VarTip {
    tip: Option<Tip>,
    edit: Option<Edit>,
}

/// Dismisses any open variable hover card or inline edit popover (e.g. on tab switch, close,
/// scroll, or Quick Open).
pub fn dismiss_var_tip(cx: &mut App) {
    let Some(tip) = cx.try_global::<VarTipGlobal>().map(|g| g.0.clone()) else { return };
    tip.update(cx, |t, cx| {
        if t.tip.take().is_some() || t.edit.take().is_some() {
            cx.notify();
        }
    });
}

impl VarTip {
    fn open_editor(
        &mut self,
        name: String,
        bounds: Bounds<Pixels>,
        scope: &VarScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if name.starts_with('$') {
            return;
        }
        let scope = scope.borrow();
        let Some(on_edit) = scope.on_edit.clone() else { return };
        let (note, original) = match (scope.value(&name), scope.source(&name), &scope.home) {
            (Some(value), Some(source), _) => (format!("Folder {source}"), value.to_string()),
            (Some(value), None, _) => (String::new(), value.to_string()),
            (None, _, Some(home)) => (format!("New variable in folder {home}"), String::new()),
            (None, _, None) => return,
        };
        drop(scope);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Value").default_value(original.clone()));
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.commit(window, cx);
            }
        });
        self.tip = None;
        self.edit = Some(Edit { name, bounds, note, original, input, on_edit, _sub: sub });
        cx.notify();
    }

    /// Save the edited value (if it changed) and close the card.
    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.take() else { return };
        cx.notify();
        let value = edit.input.read(cx).value().to_string();
        if value != edit.original || edit.note.starts_with("New") {
            let (f, name) = (edit.on_edit.clone(), edit.name.clone());
            window.defer(cx, move |window, cx| f(&name, &value, window, cx));
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.edit.take().is_some() {
            cx.notify();
        }
    }

    fn render_edit(&self, edit: &Edit, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let card = div()
            .occlude()
            .w(px(340.))
            .px_3()
            .py_2()
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .flex()
            .flex_col()
            .gap_2()
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.commit(window, cx)))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.cancel(cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(format!("{{{{{}}}}}", edit.name)),
                    )
                    .child(div().truncate().text_size(px(12.)).text_color(theme.muted_foreground).child(edit.note.clone())),
            )
            .child(Input::new(&edit.input).font_family(mono).text_size(px(13.)))
            .child(div().text_size(px(11.5)).text_color(theme.muted_foreground).child("Enter to save · Esc to cancel"));
        deferred(
            anchored()
                .position(point(edit.bounds.left(), edit.bounds.bottom() + px(6.)))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(10)
        .into_any_element()
    }
}

struct VarTipGlobal(Entity<VarTip>);
impl Global for VarTipGlobal {}

impl Render for VarTip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(edit) = &self.edit {
            return self.render_edit(edit, cx);
        }
        let Some(tip) = &self.tip else { return div().into_any_element() };
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        let (value, color, note): (String, Hsla, Option<String>) = match &tip.info {
            Info::Value { raw, resolved } => (
                if raw.is_empty() { "(empty)".into() } else { raw.clone() },
                theme.foreground,
                resolved.as_ref().map(|r| format!("→ {r}")),
            ),
            Info::Dynamic(desc) => ((*desc).into(), theme.muted_foreground, None),
            Info::Undefined => ("Not defined in this folder or its parents".into(), theme.danger, None),
        };
        let card = div()
            .occlude()
            .max_w(px(420.))
            .px_3()
            .py_2()
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_family(mono.clone())
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(format!("{{{{{}}}}}", tip.name)),
            )
            .child(div().font_family(mono.clone()).text_size(px(13.)).text_color(color).child(value))
            .when_some(note, |el, note| {
                el.child(div().font_family(mono).text_size(px(12.)).text_color(theme.muted_foreground).child(note))
            });
        deferred(
            anchored()
                .position(point(tip.bounds.left(), tip.bounds.bottom() + px(6.)))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(10)
        .into_any_element()
    }
}

// ------------------------------------------------------------------ autocomplete

pub struct VarCompletion {
    input: WeakEntity<InputState>,
    scope: VarScope,
    /// (name, value or description)
    items: Vec<(String, String)>,
    /// Range to replace: from `{{` to the cursor (plus a directly following `}}`).
    range: Option<Range<usize>>,
    selected: Option<IndexPath>,
}

impl VarCompletion {
    fn compute(&mut self, cx: &App) {
        self.items.clear();
        self.range = None;
        let Some(input) = self.input.upgrade() else { return };
        let state = input.read(cx);
        let text = state.value();
        let cursor = state.cursor().min(text.len());
        let before = &text[..cursor];
        let Some(open) = before.rfind("{{") else { return };
        let partial = &before[open + 2..];
        if partial.contains("}}") || partial.chars().any(|c| c.is_whitespace() && c != ' ' || "{}\"'/?&=".contains(c)) {
            return;
        }
        let query = partial.trim().to_lowercase();
        let end = if text[cursor..].starts_with("}}") { cursor + 2 } else { cursor };

        let scope = self.scope.borrow();
        let mut seen = std::collections::HashSet::new();
        let mut items: Vec<(String, String)> = scope
            .vars
            .iter()
            .rev()
            .filter(|(k, _)| !k.is_empty() && seen.insert(k.clone()))
            .filter(|(k, _)| k.to_lowercase().contains(&query))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        items.sort_by_key(|(k, _)| (!k.to_lowercase().starts_with(&query), k.to_lowercase()));
        let show_dynamic = query.starts_with('$') || items.is_empty() || query.is_empty();
        items.extend(
            DYNAMIC
                .iter()
                .filter(|(n, _)| show_dynamic && n.to_lowercase().contains(&query))
                .map(|(n, d)| (n.to_string(), d.to_string())),
        );
        // Nothing to offer when the typed name is already complete and unique.
        if items.len() == 1 && items[0].0.to_lowercase() == query && end > cursor {
            items.clear();
        }
        self.items = items;
        if !self.items.is_empty() {
            self.range = Some(open..end);
        }
    }
}

impl ListDelegate for VarCompletion {
    type Item = ListItem;

    fn perform_search(&mut self, _query: &str, window: &mut Window, cx: &mut Context<ListState<Self>>) -> Task<()> {
        self.compute(cx);
        if self.items.is_empty() {
            return Task::ready(());
        }
        // Highlight the first match so Enter accepts it right away.
        cx.spawn_in(window, async move |this, cx| {
            this.update_in(cx, |list, window, cx| {
                list.set_selected_index(Some(IndexPath::default()), window, cx);
            })
            .ok();
        })
    }

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.items.len()
    }

    fn render_item(&mut self, ix: IndexPath, _: &mut Window, cx: &mut Context<ListState<Self>>) -> Option<ListItem> {
        let (name, value) = self.items.get(ix.row)?;
        let theme = cx.theme();
        let mono = theme.mono_font_family.clone();
        Some(
            ListItem::new(ix.row).selected(self.selected == Some(ix)).child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .font_family(mono)
                    .text_size(px(13.))
                    .child(div().flex_none().text_color(rgb(palette::ACCENT)).child(name.clone()))
                    .child(div().min_w_0().truncate().text_color(theme.muted_foreground).child(value.clone())),
            ),
        )
    }

    fn set_selected_index(&mut self, ix: Option<IndexPath>, _: &mut Window, _: &mut Context<ListState<Self>>) {
        self.selected = ix;
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        self.accept(self.selected, window, cx);
    }

    fn cancel(&mut self, _: &mut Window, _: &mut Context<ListState<Self>>) {
        self.items.clear();
        self.range = None;
    }
}

impl VarCompletion {
    /// Insert the item at `ix` (or the first one). Returns false when the popup has nothing to offer.
    fn accept(&mut self, ix: Option<IndexPath>, window: &mut Window, cx: &mut Context<ListState<Self>>) -> bool {
        let row = ix.map(|ix| ix.row).unwrap_or(0);
        let Some((name, _)) = self.items.get(row).cloned() else { return false };
        let Some(range) = self.range.clone() else { return false };
        let Some(input) = self.input.upgrade() else { return false };
        self.items.clear();
        self.range = None;
        let defined = name.starts_with('$') || self.scope.borrow().defines(&name);
        let id = format!("{}{name}", if defined { "d:" } else { "u:" });
        let token = InlineToken::new(id, format!("{{{{{name}}}}}")).with_label(name);
        input.update(cx, |state, cx| {
            let _ = state.replace_range_with_token(range, token, window, cx);
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::find_vars;
    use core::prelude::v1::test;

    #[test]
    fn finds_vars() {
        let t = "{{base_url}}/x/{{ id }}?a={{b";
        let v = find_vars(t);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], (0..12, "base_url".to_string()));
        assert_eq!(v[1].1, "id");
        assert_eq!(find_vars("{{a {{b}}")[0].1, "b");
    }
}
