mod actions;
mod app;
mod assets;
mod auth_editor;
mod folder_view;
mod inherit;
mod kv_editor;
mod palette;
mod request_view;
mod response_view;
mod sidebar;
mod state;
mod theme;
mod var_input;
mod widgets;

use gpui::*;
use gpui_component::{Root, TitleBar};

fn main() {
    gpui_platform::application().with_assets(assets::Assets).run(|cx: &mut App| {
        gpui_component::init(cx);
        state::init(cx);
        theme::init(cx);
        actions::init(cx);
        request_view::init(cx);
        var_input::init(cx);
        app::init(cx);

        // Quit when the last window closes.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        // Roomy by default, but never more than 90% of the screen.
        let screen = cx.primary_display().map(|d| d.bounds().size).unwrap_or(size(px(1600.), px(1000.)));
        let window_size = size(px(1520.).min(screen.width * 0.9), px(960.).min(screen.height * 0.9));
        let bounds = Bounds::centered(None, window_size, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(760.), px(480.))),
            titlebar: Some(TitlebarOptions {
                title: Some("slopman".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(12.), px(11.))),
            }),
            app_id: Some("slopman".into()),
            ..TitleBar::window_options()
        };
        cx.open_window(options, |window, cx| {
            let view = cx.new(|cx| app::SlopApp::new(window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        })
        .detach();
        cx.activate(true);
    });
}
