//! Small shared UI pieces for the request/folder editors (underline tabs, segmented control,
//! section labels). OWNER: request agent.
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{ActiveTheme as _, h_flex};

/// Height of the compact rows used by the key/value tables and tab strips.
pub const ROW_H: Pixels = px(32.);
/// Height of the tab strips / status row under the URL bar.
pub const TAB_BAR_H: Pixels = px(34.);

/// Mono font family of the current theme.
pub fn mono(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

/// A Zed-style underline tab: muted label, foreground + accent underline when selected.
/// An optional badge is shown as a small muted suffix ("Headers 2", "Body JSON").
pub fn underline_tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    badge: Option<SharedString>,
    selected: bool,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    h_flex()
        .id(id)
        .h_full()
        .px_3()
        .gap_1p5()
        .items_center()
        .text_size(px(13.))
        .cursor_pointer()
        .border_b_2()
        .border_color(if selected { theme.primary } else { transparent_black() })
        .text_color(if selected { theme.foreground } else { theme.muted_foreground })
        .when(!selected, |this| {
            let hover = theme.foreground;
            this.hover(move |s| s.text_color(hover))
        })
        .child(label.into())
        .when_some(badge, |this, badge| {
            this.child(div().text_size(px(12.)).text_color(theme.muted_foreground).child(badge))
        })
}

/// A compact segmented control. `on_select` receives the index of the clicked option.
pub fn segmented(
    id: impl Into<ElementId>,
    options: &[&'static str],
    selected: usize,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let theme = cx.theme();
    let on_select = std::rc::Rc::new(on_select);
    let id: ElementId = id.into();
    h_flex()
        .id(id)
        .h(px(28.))
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(5.))
        .border_1()
        .border_color(theme.border)
        .children(options.iter().enumerate().map(|(ix, label)| {
            let is_sel = ix == selected;
            let on_select = on_select.clone();
            div()
                .id(ix)
                .h_full()
                .px_2()
                .flex()
                .items_center()
                .rounded(px(3.))
                .text_size(px(12.))
                .cursor_pointer()
                .when(is_sel, |this| this.bg(theme.secondary).text_color(theme.foreground))
                .when(!is_sel, |this| {
                    let hover = theme.foreground;
                    this.text_color(theme.muted_foreground).hover(move |s| s.text_color(hover))
                })
                .child(*label)
                .on_click(move |_, window, cx| on_select(ix, window, cx))
        }))
}

/// Small muted section label (like Zed's settings / panel headers).
pub fn section_label(label: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().muted_foreground)
        .child(label.into())
}

/// Muted helper text.
pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_size(px(12.)).text_color(cx.theme().muted_foreground).child(text.into())
}

/// Badge text for a count; None when zero.
pub fn count_badge(count: usize) -> Option<SharedString> {
    (count > 0).then(|| count.to_string().into())
}
