//! Zed-like dark theme. OWNER: shell agent. Other modules may use the pub helpers below.
use gpui::{App, Hsla, rgb};
use gpui_component::input::CursorBlink;
use gpui_component::{Theme, ThemeConfig, ThemeMode};
use slopman_core::Method;
use std::rc::Rc;

/// Palette from DESIGN.md (also handy for custom-drawn shell elements).
pub mod palette {
    pub const BG: u32 = 0x1e1f22;
    pub const ELEVATED: u32 = 0x26282c;
    pub const SELECTED: u32 = 0x2b2d31;
    pub const BORDER: u32 = 0x2a2c30;
    pub const TEXT: u32 = 0xd4d6db;
    pub const MUTED: u32 = 0x8b8e96;
    pub const PLACEHOLDER: u32 = 0x5c5f66;
    pub const ACCENT: u32 = 0x4f8ff7;
}

const THEME_JSON: &str = r##"{
  "name": "Slopman Dark",
  "mode": "dark",
  "font.size": 14,
  "mono_font.family": "Menlo",
  "mono_font.size": 13.5,
  "radius": 4,
  "radius.lg": 6,
  "shadow": false,
  "colors": {
    "background": "#1e1f22",
    "foreground": "#d4d6db",
    "border": "#2a2c30",
    "input.border": "#303237",
    "caret": "#d4d6db",
    "ring": "#4f8ff7",
    "selection.background": "#4f8ff74d",
    "overlay": "#0000004d",
    "window.border": "#2a2c30",

    "muted.background": "#26282c",
    "muted.foreground": "#8b8e96",
    "accent.background": "#2b2d31",
    "accent.foreground": "#d4d6db",
    "popover.background": "#222326",
    "popover.foreground": "#d4d6db",

    "primary.background": "#4f8ff7",
    "primary.hover.background": "#639cf8",
    "primary.active.background": "#3f7fe6",
    "primary.foreground": "#ffffff",
    "secondary.background": "#26282c",
    "secondary.hover.background": "#2b2d31",
    "secondary.active.background": "#313338",
    "secondary.foreground": "#d4d6db",

    "button.background": "#00000000",
    "button.hover.background": "#2b2d31",
    "button.active.background": "#313338",
    "button.foreground": "#d4d6db",
    "button.primary.background": "#4f8ff7",
    "button.primary.hover.background": "#639cf8",
    "button.primary.active.background": "#3f7fe6",
    "button.primary.foreground": "#ffffff",
    "button.secondary.background": "#26282c",
    "button.secondary.hover.background": "#2b2d31",
    "button.secondary.active.background": "#313338",
    "button.secondary.foreground": "#d4d6db",
    "button.danger.background": "#e06c75",
    "button.danger.hover.background": "#e57e86",
    "button.danger.active.background": "#c95c65",
    "button.danger.foreground": "#ffffff",

    "danger.background": "#e06c75",
    "danger.foreground": "#ffffff",
    "success.background": "#7ec699",
    "success.foreground": "#18191b",
    "warning.background": "#e5c07b",
    "warning.foreground": "#18191b",
    "info.background": "#74ade8",
    "info.foreground": "#18191b",

    "link": "#4f8ff7",
    "link.hover": "#74a6f9",
    "link.active": "#3f7fe6",
    "drag.border": "#4f8ff7",
    "drop_target.background": "#4f8ff726",

    "list.background": "#1e1f22",
    "list.hover.background": "#26282c",
    "list.active.background": "#2b2d31",
    "list.active.border": "#4f8ff700",
    "list.even.background": "#1e1f22",
    "list.head.background": "#18191b",
    "list.highlight.foreground": "#4f8ff7",

    "table.background": "#1e1f22",
    "table.head.background": "#18191b",
    "table.head.foreground": "#8b8e96",
    "table.hover.background": "#26282c",
    "table.active.background": "#2b2d31",
    "table.row.border": "#2a2c30",

    "sidebar.background": "#18191b",
    "sidebar.foreground": "#d4d6db",
    "sidebar.border": "#2a2c30",
    "sidebar.accent.background": "#2b2d31",
    "sidebar.accent.foreground": "#d4d6db",
    "sidebar.primary.background": "#4f8ff7",
    "sidebar.primary.foreground": "#ffffff",

    "title_bar.background": "#18191b",
    "title_bar.border": "#2a2c30",
    "status_bar.background": "#18191b",
    "status_bar.border": "#2a2c30",

    "tab_bar.background": "#18191b",
    "tab_bar.segmented.background": "#26282c",
    "tab.background": "#00000000",
    "tab.foreground": "#8b8e96",
    "tab.active.background": "#1e1f22",
    "tab.active.foreground": "#d4d6db",

    "scrollbar.background": "#00000000",
    "scrollbar.thumb.background": "#d4d6db26",
    "scrollbar.thumb.hover.background": "#d4d6db40",

    "switch.background": "#3a3d43",
    "switch.thumb.background": "#d4d6db",
    "slider.background": "#4f8ff7",
    "slider.thumb.background": "#d4d6db",
    "progress.bar.background": "#4f8ff7",
    "skeleton.background": "#26282c",
    "accordion.background": "#1e1f22",
    "group_box.background": "#1b1c1f",
    "group_box.foreground": "#d4d6db",
    "description_list.label.background": "#18191b",
    "description_list.label.foreground": "#8b8e96",

    "base.red": "#e06c75",
    "base.red.light": "#e88b92",
    "base.green": "#7ec699",
    "base.green.light": "#9dd6b2",
    "base.blue": "#74ade8",
    "base.blue.light": "#95c1ee",
    "base.yellow": "#e5c07b",
    "base.yellow.light": "#ecd09c",
    "base.magenta": "#c678dd",
    "base.magenta.light": "#d498e5",
    "base.cyan": "#56b6c2",
    "base.cyan.light": "#7dc8d1"
  },
  "highlight": {
    "editor.foreground": "#d4d6db",
    "editor.background": "#1e1f22",
    "editor.active_line.background": "#24262a",
    "editor.line_number": "#4e5157",
    "editor.active_line_number": "#a9acb3",
    "editor.invisible": "#5c5f6666",
    "conflict": "#e5c07b",
    "created": "#7ec699",
    "created.background": "#1f3327",
    "deleted": "#e06c75",
    "deleted.background": "#3a2023",
    "error": "#e06c75",
    "error.background": "#3a2023",
    "error.border": "#e06c75",
    "hidden": "#5c5f66",
    "hint": "#8b8e96",
    "hint.background": "#26282c",
    "hint.border": "#2a2c30",
    "info": "#74ade8",
    "info.background": "#1f2b3a",
    "info.border": "#4f8ff7",
    "modified": "#e5c07b",
    "modified.background": "#3a3222",
    "predictive": "#5c5f66",
    "success": "#7ec699",
    "success.background": "#1f3327",
    "warning": "#e5c07b",
    "warning.background": "#3a3222",
    "warning.border": "#e5c07b",
    "syntax": {
      "attribute": { "color": "#74ade8" },
      "boolean": { "color": "#d19a66" },
      "comment": { "color": "#5c6370", "font_style": "italic" },
      "comment.doc": { "color": "#6b7280" },
      "constant": { "color": "#d19a66" },
      "constructor": { "color": "#74ade8" },
      "embedded": { "color": "#d4d6db" },
      "emphasis": { "font_style": "italic" },
      "emphasis.strong": { "font_weight": 700 },
      "function": { "color": "#74ade8" },
      "keyword": { "color": "#c678dd" },
      "link_text": { "color": "#74ade8", "font_style": "normal" },
      "link_uri": { "color": "#56b6c2", "font_style": "italic" },
      "number": { "color": "#d19a66" },
      "operator": { "color": "#8b8e96" },
      "property": { "color": "#e06c75" },
      "punctuation": { "color": "#8b8e96" },
      "punctuation.bracket": { "color": "#8b8e96" },
      "punctuation.delimiter": { "color": "#8b8e96" },
      "string": { "color": "#98c379" },
      "string.escape": { "color": "#56b6c2" },
      "string.regex": { "color": "#56b6c2" },
      "string.special": { "color": "#98c379" },
      "string.special.symbol": { "color": "#98c379" },
      "tag": { "color": "#e06c75" },
      "text.literal": { "color": "#98c379" },
      "title": { "color": "#e5c07b", "font_weight": 600 },
      "type": { "color": "#e5c07b" },
      "variable": { "color": "#d4d6db" },
      "variable.special": { "color": "#c678dd" }
    }
  }
}"##;

/// Installs the Slopman dark theme (always dark, regardless of the system appearance).
pub fn init(cx: &mut App) {
    let config: ThemeConfig = match serde_json::from_str(THEME_JSON) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("slopman: invalid built-in theme: {err}");
            Theme::change(ThemeMode::Dark, None, cx);
            return;
        }
    };
    let config = Rc::new(config);
    // Switch to dark first (loads the default dark theme as the base), then apply ours on top.
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.apply_config(&config);
        theme.font_size = gpui::px(14.);
        theme.radius = gpui::px(4.);
        theme.radius_lg = gpui::px(6.);
        theme.shadow = false;
        theme.focus_ring = false;
        // Blink briefly after activity, then keep the caret steady: no timer while idle.
        theme.cursor_blink = CursorBlink::blinking(std::time::Duration::from_millis(530))
            .with_idle_timeout(std::time::Duration::from_secs(6));
    });
}

/// Color for the HTTP method label (sidebar, tabs, method picker).
pub fn method_color(method: Method) -> Hsla {
    match method {
        Method::Get => rgb(0x7ec699).into(),
        Method::Post => rgb(0xe5c07b).into(),
        Method::Put => rgb(0x74ade8).into(),
        Method::Patch => rgb(0xc678dd).into(),
        Method::Delete => rgb(0xe06c75).into(),
        Method::Head | Method::Options => rgb(0x8b8e96).into(),
    }
}

/// Short method label used in the sidebar and tabs (fits a fixed-width column).
pub fn method_short(method: Method) -> &'static str {
    match method {
        Method::Get => "GET",
        Method::Post => "POST",
        Method::Put => "PUT",
        Method::Patch => "PATCH",
        Method::Delete => "DEL",
        Method::Head => "HEAD",
        Method::Options => "OPT",
    }
}

/// Color for an HTTP status code badge.
pub fn status_color(status: u16) -> Hsla {
    match status {
        200..=299 => rgb(0x7ec699).into(),
        300..=399 => rgb(0x74ade8).into(),
        400..=499 => rgb(0xe5c07b).into(),
        _ => rgb(0xe06c75).into(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn built_in_theme_parses() {
        let config: gpui_component::ThemeConfig = serde_json::from_str(super::THEME_JSON).unwrap();
        assert!(config.mode.is_dark());
        assert!(config.highlight.is_some());
    }
}
