//! Reusable key/value table editor (params, headers, form, folder variables). OWNER: request agent.
//!
//! Rows: [enabled checkbox][key][value][delete]. There is always one trailing empty row; typing
//! into it turns it into a real row and appends a new empty one. Read-only "inherited" rows
//! (e.g. folder headers/variables from parent folders) can be shown muted above the editable rows.
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use slopman_core::KeyValue;

use crate::var_input::{VarInput, VarScope};
use crate::widgets::{ROW_H, mono};

pub enum KvEditorEvent {
    /// Rows were edited by the user (not emitted for `set_rows`).
    Changed,
}

/// A read-only row inherited from a parent scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InheritedRow {
    pub key: String,
    pub value: String,
    /// Where it comes from, e.g. the folder name.
    pub source: String,
    /// The folder it comes from.
    pub source_id: slopman_core::Id,
}

struct Row {
    id: usize,
    enabled: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
    value_var: Option<VarInput>,
    _subs: [Subscription; 2],
}

pub struct KvEditor {
    rows: Vec<Row>,
    inherited: Vec<InheritedRow>,
    /// Compare inherited keys case-insensitively when marking them overridden (headers).
    case_insensitive: bool,
    next_id: usize,
    key_placeholder: SharedString,
    value_placeholder: SharedString,
    scope: Option<VarScope>,
}

impl EventEmitter<KvEditorEvent> for KvEditor {}

impl KvEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_placeholders("Key", "Value", window, cx)
    }

    pub fn with_placeholders(
        key: impl Into<SharedString>,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            rows: Vec::new(),
            inherited: Vec::new(),
            case_insensitive: false,
            next_id: 0,
            key_placeholder: key.into(),
            value_placeholder: value.into(),
            scope: None,
        };
        this.push_row(&KeyValue::new("", ""), window, cx);
        this
    }

    /// Mark inherited rows as overridden by local rows with a case-insensitive key match.
    pub fn case_insensitive(mut self, yes: bool) -> Self {
        self.case_insensitive = yes;
        self
    }

    /// Make value cells variable-aware ({{var}} pills, autocomplete, hover).
    pub fn with_vars(mut self, scope: &VarScope, window: &mut Window, cx: &mut Context<Self>) -> Self {
        self.scope = Some(scope.clone());
        for row in &mut self.rows {
            row.value_var = Some(VarInput::attach(&row.value, scope, window, cx));
        }
        self
    }

    /// Re-color variable pills after the scope changed.
    pub fn refresh_vars(&mut self, cx: &mut Context<Self>) {
        for row in &self.rows {
            if let Some(var) = &row.value_var {
                var.refresh(cx);
            }
        }
    }

    fn push_row(&mut self, kv: &KeyValue, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_id;
        self.next_id += 1;
        let (kp, vp) = (self.key_placeholder.clone(), self.value_placeholder.clone());
        let key = cx.new(|cx| InputState::new(window, cx).placeholder(kp).default_value(kv.key.clone()));
        let value =
            cx.new(|cx| InputState::new(window, cx).placeholder(vp).default_value(kv.value.clone()));
        let s1 = cx.subscribe_in(&key, window, move |this, _, ev: &InputEvent, window, cx| {
            this.on_input(id, ev, window, cx)
        });
        let s2 = cx.subscribe_in(&value, window, move |this, _, ev: &InputEvent, window, cx| {
            this.on_input(id, ev, window, cx)
        });
        let value_var = self.scope.as_ref().map(|scope| VarInput::attach(&value, scope, window, cx));
        self.rows.push(Row { id, enabled: kv.enabled, key, value, value_var, _subs: [s1, s2] });
    }

    fn on_input(&mut self, id: usize, ev: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let InputEvent::Change = ev {
            if self.rows.last().is_some_and(|r| r.id == id) {
                self.push_row(&KeyValue::new("", ""), window, cx);
            }
            cx.emit(KvEditorEvent::Changed);
            cx.notify();
        }
    }

    /// Replace all rows (reuses existing input entities). Does not emit `Changed`.
    pub fn set_rows(&mut self, rows: &[KeyValue], window: &mut Window, cx: &mut Context<Self>) {
        let n = rows.len();
        self.rows.truncate(n + 1);
        while self.rows.len() < n + 1 {
            self.push_row(&KeyValue::new("", ""), window, cx);
        }
        let empty = KeyValue::new("", "");
        for (row, kv) in self.rows.iter_mut().zip(rows.iter().chain(std::iter::once(&empty))) {
            row.enabled = kv.enabled;
            for (state, text) in [(&row.key, &kv.key), (&row.value, &kv.value)] {
                if state.read(cx).value().as_ref() != text.as_str() {
                    state.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
                }
            }
        }
        self.refresh_vars(cx);
        cx.notify();
    }

    /// Current rows, excluding the trailing empty row.
    pub fn rows(&self, cx: &App) -> Vec<KeyValue> {
        let last = self.rows.len().saturating_sub(1);
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(ix, r)| {
                let key = r.key.read(cx).value().to_string();
                let value = r.value.read(cx).value().to_string();
                if ix == last && key.is_empty() && value.is_empty() {
                    None
                } else {
                    Some(KeyValue { key, value, enabled: r.enabled })
                }
            })
            .collect()
    }

    /// Number of enabled rows with a non-empty key (for tab badges).
    pub fn count(&self, cx: &App) -> usize {
        self.rows.iter().filter(|r| r.enabled && !r.key.read(cx).value().trim().is_empty()).count()
    }

    pub fn set_inherited(&mut self, rows: Vec<InheritedRow>, cx: &mut Context<Self>) {
        if self.inherited != rows {
            self.inherited = rows;
            cx.notify();
        }
    }

    fn remove_row(&mut self, id: usize, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        if let Some(ix) = self.rows.iter().position(|r| r.id == id) {
            if ix != last {
                self.rows.remove(ix);
                cx.emit(KvEditorEvent::Changed);
                cx.notify();
            }
        }
    }

    fn toggle_row(&mut self, id: usize, enabled: bool, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.id == id) {
            row.enabled = enabled;
            cx.emit(KvEditorEvent::Changed);
            cx.notify();
        }
    }

    fn local_key_overrides(&self, key: &str, cx: &App) -> bool {
        self.rows.iter().any(|r| {
            if !r.enabled {
                return false;
            }
            let k = r.key.read(cx).value();
            let k = k.trim();
            if self.case_insensitive { k.eq_ignore_ascii_case(key) } else { k == key }
        })
    }
}

impl Render for KvEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let fg = theme.foreground;
        let focus_bg = theme.secondary.opacity(0.5);
        let font = mono(cx);
        let last = self.rows.len().saturating_sub(1);

        let cell = |focused: bool| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .when(focused, |this| this.bg(focus_bg))
        };

        let inherited = self.inherited.iter().enumerate().map(|(ix, row)| {
            let overridden = self.local_key_overrides(&row.key, cx);
            h_flex()
                .id(("inherited", ix))
                .h(ROW_H)
                .w_full()
                .border_b_1()
                .border_color(border)
                .text_color(muted)
                .when(overridden, |this| this.opacity(0.5))
                .child(div().w(px(28.)).flex_none())
                .child(
                    cell(false)
                        .px_2()
                        .font_family(font.clone())
                        .text_size(px(13.5))
                        .child(div().truncate().child(row.key.clone())),
                )
                .child(
                    cell(false)
                        .px_2()
                        .gap_2()
                        .justify_between()
                        .border_l_1()
                        .border_color(border)
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(font.clone())
                                .text_size(px(13.5))
                                .child(row.value.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .child(if overridden {
                                    format!("overridden · from {}", row.source)
                                } else {
                                    format!("from {}", row.source)
                                }),
                        ),
                )
                .child(div().w(px(28.)).flex_none())
        });

        let rows = self.rows.iter().enumerate().map(|(ix, row)| {
            let id = row.id;
            let is_trailing = ix == last;
            let text_color = if row.enabled { fg } else { muted };
            let key_focused = row.key.read(cx).focus_handle(cx).is_focused(window);
            let value_focused = row.value.read(cx).focus_handle(cx).is_focused(window);
            let group = SharedString::from(format!("kv-row-{id}"));
            h_flex()
                .id(("row", id))
                .group(group.clone())
                .h(ROW_H)
                .w_full()
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .w(px(28.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!is_trailing, |this| {
                            this.child(
                                Checkbox::new(("enabled", id))
                                    .small()
                                    .checked(row.enabled)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        this.toggle_row(id, *checked, cx)
                                    })),
                            )
                        }),
                )
                .child(
                    cell(key_focused).child(
                        Input::new(&row.key)
                            .appearance(false)
                            .small()
                            .font_family(font.clone())
                            .text_size(px(13.5))
                            .text_color(text_color),
                    ),
                )
                .child(
                    cell(value_focused).border_l_1().border_color(border).child(
                        {
                            let font = font.clone();
                            let style = move |input: Input| {
                                input
                                    .appearance(false)
                                    .small()
                                    .font_family(font)
                                    .text_size(px(13.5))
                                    .text_color(text_color)
                            };
                            match &row.value_var {
                                Some(var) => var.render(style).into_any_element(),
                                None => style(Input::new(&row.value)).into_any_element(),
                            }
                        },
                    ),
                )
                .child(
                    div()
                        .w(px(28.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!is_trailing, |this| {
                            this.child(
                                div().opacity(0.).group_hover(group, |s| s.opacity(1.)).child(
                                    Button::new(("remove", id))
                                        .ghost()
                                        .small()
                                        .icon(IconName::Close)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.remove_row(id, cx)
                                        })),
                                ),
                            )
                        }),
                )
        });

        v_flex().w_full().children(inherited)
            .children(rows)
    }
}
