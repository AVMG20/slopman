//! Quick open (cmd-p): fuzzy-ish search over requests and folders. OWNER: shell agent.
use crate::sidebar::method_label;
use crate::state::{Item, Tree};
use crate::theme::palette;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_component::{Icon, IconName, h_flex, v_flex};
use std::rc::Rc;

const MAX_RESULTS: usize = 50;

pub enum PaletteEvent {
    Confirm(Item),
    Dismiss,
}

impl EventEmitter<PaletteEvent> for QuickOpenView {}

struct Match {
    item: Item,
    name: SharedString,
    path: SharedString,
    method: Option<slopman_core::Method>,
}

pub struct QuickOpenView {
    tree: Rc<Tree>,
    input: Entity<InputState>,
    matches: Vec<Match>,
    selected: usize,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl QuickOpenView {
    pub fn new(tree: Rc<Tree>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Open request…"));
        let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, _window, cx| match ev {
            InputEvent::Change => {
                let q = input.read(cx).value().to_string();
                this.update_matches(&q);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.confirm(cx),
            _ => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let mut this = Self {
            tree,
            input,
            matches: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            _subscription: sub,
        };
        this.update_matches("");
        this
    }

    fn update_matches(&mut self, query: &str) {
        let q: Vec<char> = query.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        let tree = &self.tree;
        let mut scored: Vec<(i64, Match)> = Vec::new();
        for r in &tree.requests {
            let path = tree.folder_breadcrumb(r.folder_id);
            let name_score = fuzzy_score(&q, &r.name);
            let full_score = fuzzy_score(&q, &format!("{path} {}", r.name)).map(|s| s - 20);
            if let Some(score) = name_score.max(full_score) {
                scored.push((
                    score,
                    Match { item: Item::Request(r.id), name: r.name.clone().into(), path: path.into(), method: Some(r.method) },
                ));
            }
        }
        for f in &tree.folders {
            if let Some(score) = fuzzy_score(&q, &f.name) {
                scored.push((
                    score - 5,
                    Match {
                        item: Item::Folder(f.id),
                        name: f.name.clone().into(),
                        path: tree.folder_breadcrumb(f.parent_id).into(),
                        method: None,
                    },
                ));
            }
        }
        // Stable sort keeps tree order among equal scores.
        scored.sort_by_key(|m| std::cmp::Reverse(m.0));
        self.matches = scored.into_iter().take(MAX_RESULTS).map(|(_, m)| m).collect();
        self.selected = 0;
        self.scroll.scroll_to_item(0);
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        match self.matches.get(self.selected) {
            Some(m) => cx.emit(PaletteEvent::Confirm(m.item)),
            None => cx.emit(PaletteEvent::Dismiss),
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.matches.is_empty() {
            return;
        }
        let len = self.matches.len() as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(len)) as usize;
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }
}

impl Focusable for QuickOpenView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for QuickOpenView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<AnyElement> = self
            .matches
            .iter()
            .enumerate()
            .map(|(ix, m)| {
                let selected = ix == self.selected;
                h_flex()
                    .id(ix)
                    .h(px(28.))
                    .flex_none()
                    .px(px(10.))
                    .gap(px(8.))
                    .rounded(px(4.))
                    .text_size(px(14.))
                    .when(selected, |el| el.bg(rgb(palette::SELECTED)))
                    .when(!selected, |el| el.hover(|s| s.bg(rgb(palette::ELEVATED))))
                    .map(|el| match m.method {
                        Some(method) => el.child(method_label(method, cx)),
                        None => el.child(
                            div()
                                .w(px(34.))
                                .flex_none()
                                .child(Icon::new(IconName::Folder).size(px(13.)).text_color(rgb(palette::MUTED))),
                        ),
                    })
                    .child(div().flex_none().max_w(px(300.)).truncate().text_color(rgb(palette::TEXT)).child(m.name.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .text_color(rgb(palette::PLACEHOLDER))
                            .child(m.path.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = ix;
                        this.confirm(cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();

        v_flex()
            .w(px(560.))
            .max_h(px(420.))
            .bg(rgb(0x222326))
            .border_1()
            .border_color(rgb(palette::BORDER))
            .rounded(px(6.))
            .shadow_lg()
            .overflow_hidden()
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.move_selection(-1, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.move_selection(1, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(PaletteEvent::Dismiss)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Dismiss)))
            .child(
                div()
                    .flex_none()
                    .px(px(6.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(rgb(palette::BORDER))
                    .child(Input::new(&self.input).appearance(false)),
            )
            .child(
                v_flex()
                    .id("quick-open-results")
                    .flex_1()
                    .min_h_0()
                    .p(px(4.))
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .children(rows)
                    .when(empty, |el| {
                        el.child(
                            div()
                                .px(px(10.))
                                .py(px(8.))
                                .text_size(px(14.))
                                .text_color(rgb(palette::PLACEHOLDER))
                                .child("No matches"),
                        )
                    }),
            )
    }
}

/// Subsequence match with bonuses for consecutive chars, word starts and prefix.
/// Returns None if `query` is not a subsequence of `text`.
fn fuzzy_score(query: &[char], text: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let chars: Vec<char> = text.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut score = 0i64;
    let mut qi = 0;
    let mut prev_match: Option<usize> = None;
    for (i, &c) in chars.iter().enumerate() {
        if qi < query.len() && c == query[qi] {
            score += 1;
            if prev_match == Some(i.wrapping_sub(1)) {
                score += 5;
            }
            if i == 0 {
                score += 8;
            } else if !chars[i - 1].is_alphanumeric() {
                score += 4;
            }
            prev_match = Some(i);
            qi += 1;
        }
    }
    if qi < query.len() {
        return None;
    }
    // Prefer shorter texts and contiguous substring hits.
    let joined: String = query.iter().collect();
    if chars.iter().collect::<String>().contains(&joined) {
        score += 10;
    }
    Some(score * 4 - chars.len() as i64 / 4)
}
