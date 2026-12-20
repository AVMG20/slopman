//! Response pane (status, time, size, body w/ JSON highlighting, headers). OWNER: request agent.
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState},
    kbd::Kbd,
    spinner::Spinner,
    v_flex,
};
use slopman_core::{Response, http};

use crate::theme::status_color;
use crate::widgets::{TAB_BAR_H, count_badge, mono, segmented, underline_tab};

/// Bodies larger than this are shown without syntax highlighting.
const HIGHLIGHT_LIMIT: usize = 2 * 1024 * 1024;
/// Bodies larger than this are pretty-printed off the main thread.
const SYNC_PRETTY_LIMIT: usize = 64 * 1024;

enum State {
    Empty,
    Loading { url: String },
    Error { message: String, url: String },
    Done(Arc<Response>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Body,
    Headers,
}

pub struct ResponseView {
    state: State,
    /// What was shown before the current request was sent (restored on cancel).
    before_loading: Option<State>,
    tab: Tab,
    pretty: bool,
    editor: Entity<EditorState>,
    /// Bumped whenever the shown body changes; stale background formatting results are dropped.
    generation: u64,
    format_task: Option<Task<()>>,
}

impl ResponseView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx).language("json").searchable(true).line_number(true).soft_wrap(false)
        });
        Self { state: State::Empty, before_loading: None, tab: Tab::Body, pretty: true, editor, generation: 0, format_task: None }
    }

    pub fn set_loading(&mut self, url: String, cx: &mut Context<Self>) {
        let previous = std::mem::replace(&mut self.state, State::Loading { url });
        if !matches!(previous, State::Loading { .. }) {
            self.before_loading = Some(previous);
        }
        cx.notify();
    }

    /// Leave the loading state, showing whatever was shown before the request was sent.
    pub fn cancel_loading(&mut self, cx: &mut Context<Self>) {
        if self.is_loading() {
            self.state = self.before_loading.take().unwrap_or(State::Empty);
            cx.notify();
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, State::Loading { .. })
    }

    pub fn set_error(&mut self, message: String, url: String, cx: &mut Context<Self>) {
        self.before_loading = None;
        self.state = State::Error { message, url };
        cx.notify();
    }

    pub fn set_response(&mut self, response: Response, window: &mut Window, cx: &mut Context<Self>) {
        self.before_loading = None;
        self.state = State::Done(Arc::new(response));
        self.refresh_body(window, cx);
        cx.notify();
    }

    fn set_pretty(&mut self, pretty: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.pretty != pretty {
            self.pretty = pretty;
            self.refresh_body(window, cx);
            cx.notify();
        }
    }

    fn set_editor_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        self.format_task = None;
        self.editor.update(cx, |e, cx| e.set_value(text, window, cx));
    }

    /// Re-fill the body editor from the current response (only on new response / mode toggle).
    fn refresh_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Done(resp) = &self.state else { return };
        let resp = resp.clone();
        let is_json = resp.is_json();
        let highlight = is_json && resp.body.len() <= HIGHLIGHT_LIMIT;
        self.editor.update(cx, |e, cx| {
            e.set_highlighter(if highlight { "json" } else { "text" }, cx);
            e.set_soft_wrap(!(is_json && self.pretty), window, cx);
        });
        if !(is_json && self.pretty) {
            self.set_editor_text(resp.body.clone(), window, cx);
            return;
        }
        if resp.body.len() <= SYNC_PRETTY_LIMIT {
            let text = http::pretty_json(&resp.body).unwrap_or_else(|| resp.body.clone());
            self.set_editor_text(text, window, cx);
            return;
        }
        // Large JSON: show raw immediately, swap in the pretty version when ready.
        self.set_editor_text(resp.body.clone(), window, cx);
        let generation = self.generation;
        self.format_task = Some(cx.spawn_in(window, async move |this, cx| {
            let pretty = cx.background_spawn(async move { http::pretty_json(&resp.body) }).await;
            let Some(pretty) = pretty else { return };
            this.update_in(cx, |this, window, cx| {
                if this.generation == generation {
                    this.editor.update(cx, |e, cx| e.set_value(pretty, window, cx));
                    this.generation += 1;
                }
            })
            .ok();
        }));
    }

    fn copy_body(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let row = h_flex()
            .h(TAB_BAR_H)
            .flex_none()
            .px_4()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(13.));
        match &self.state {
            State::Empty => row.child(div().text_color(muted).child("Response")),
            State::Loading { .. } => row
                .child(Spinner::new().small().color(muted))
                .child(div().text_color(muted).child("Sending…")),
            State::Error { .. } => row.child(badge("Error", theme.danger)),
            State::Done(resp) => {
                let color = status_color(resp.status);
                let status = if resp.status_text.is_empty() {
                    resp.status.to_string()
                } else {
                    format!("{} {}", resp.status, resp.status_text)
                };
                let is_json = resp.is_json();
                let headers_count = resp.headers.len();
                let entity = cx.entity().downgrade();
                row.child(badge(status, color))
                    .child(div().text_color(muted).child(format_ms(resp.elapsed_ms)))
                    .child(div().text_color(muted).child(format_size(resp.size_bytes)))
                    .when(resp.truncated, |this| {
                        this.child(div().text_size(px(12.)).text_color(theme.warning).child("Truncated"))
                    })
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .h_full()
                            .child(
                                underline_tab("resp-tab-body", "Body", None, self.tab == Tab::Body, cx)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.tab = Tab::Body;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                underline_tab(
                                    "resp-tab-headers",
                                    "Headers",
                                    count_badge(headers_count),
                                    self.tab == Tab::Headers,
                                    cx,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.tab = Tab::Headers;
                                    cx.notify();
                                })),
                            ),
                    )
                    .when(is_json && self.tab == Tab::Body, |this| {
                        this.child(segmented(
                            "resp-pretty",
                            &["Pretty", "Raw"],
                            if self.pretty { 0 } else { 1 },
                            move |ix, window, cx| {
                                entity.update(cx, |this, cx| this.set_pretty(ix == 0, window, cx)).ok();
                            },
                            cx,
                        ))
                    })
                    .child(
                        Button::new("copy-body")
                            .ghost()
                            .small()
                            .icon(IconName::Copy)
                            .tooltip("Copy body")
                            .on_click(cx.listener(|this, _, _, cx| this.copy_body(cx))),
                    )
            }
        }
    }

    fn render_headers(&self, resp: &Response, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let font = mono(cx);
        div().id("resp-headers").size_full().overflow_y_scroll().child(
            v_flex().w_full().pb_4().children(resp.headers.iter().enumerate().map(|(ix, (k, v))| {
                let line = format!("{k}: {v}");
                let group = SharedString::from(format!("resp-header-{ix}"));
                h_flex()
                    .id(("resp-header", ix))
                    .group(group.clone())
                    .w_full()
                    .min_h(px(26.))
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_start()
                    .border_b_1()
                    .border_color(theme.border)
                    .font_family(font.clone())
                    .text_size(px(13.5))
                    .hover(|s| s.bg(theme.secondary.opacity(0.4)))
                    .child(div().w(px(200.)).flex_none().text_color(theme.muted_foreground).child(k.clone()))
                    .child(div().flex_1().min_w_0().text_color(theme.foreground).child(v.clone()))
                    .child(
                        div().flex_none().opacity(0.).group_hover(group, |s| s.opacity(1.)).child(
                            Button::new(("copy-header", ix))
                                .ghost()
                                .small()
                                .icon(IconName::Copy)
                                .tooltip("Copy header")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(line.clone()))
                                }),
                        ),
                    )
            })),
        )
    }
}

fn badge(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(color.opacity(0.14))
        .text_color(color)
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn format_ms(ms: u64) -> String {
    if ms < 1000 { format!("{ms} ms") } else { format!("{:.2} s", ms as f64 / 1000.0) }
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{:.1} MB", b / KB / KB)
    }
}

impl Render for ResponseView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let content: AnyElement = match &self.state {
            State::Empty => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .text_size(px(13.))
                .text_color(muted)
                .child("Send a request to see the response")
                .child(Kbd::label("⌘↵"))
                .into_any_element(),
            State::Loading { url } => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .text_color(muted)
                .child(div().max_w(px(480.)).truncate().font_family(mono(cx)).text_size(px(12.)).child(url.clone()))
                .into_any_element(),
            State::Error { message, url } => v_flex()
                .size_full()
                .p_4()
                .gap_2()
                .child(div().text_size(px(13.)).text_color(theme.danger.opacity(0.85)).child(message.clone()))
                .child(div().font_family(mono(cx)).text_size(px(12.)).text_color(muted).child(url.clone()))
                .into_any_element(),
            State::Done(resp) => match self.tab {
                Tab::Body => div()
                    .size_full()
                    .child(Editor::new(&self.editor).readonly(true).bordered(false).appearance(false).h(relative(1.)))
                    .into_any_element(),
                Tab::Headers => {
                    let resp = resp.clone();
                    self.render_headers(&resp, cx).into_any_element()
                }
            },
        };
        v_flex()
            .size_full()
            .min_w_0()
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().w_full().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` exports a `test` attribute; use the std one.
    use core::prelude::v1::test;

    #[test]
    fn sizes_and_times() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_ms(142), "142 ms");
        assert_eq!(format_ms(1500), "1.50 s");
    }
}
