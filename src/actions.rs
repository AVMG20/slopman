//! App-level actions, key bindings and the macOS menu bar. OWNER: shell agent.
use gpui::{App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};
use gpui_component::input;

actions!(
    slopman,
    [
        Quit,
        NewRequest,
        NewFolder,
        ImportCurl,
        ImportOpenApi,
        RenameItem,
        DuplicateItem,
        DeleteItem,
        SelectPrev,
        SelectNext,
        OpenSelected,
        CollapseSelected,
        ExpandSelected,
        CloseTab,
        ToggleSidebar,
        NextTab,
        PrevTab,
        QuickOpen,
        SelectTab1,
        SelectTab2,
        SelectTab3,
        SelectTab4,
        SelectTab5,
        SelectTab6,
        SelectTab7,
        SelectTab8,
        SelectTab9,
        HideApp,
        HideOtherApps,
        ShowAllApps,
        Minimize,
        Zoom,
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("alt-cmd-h", HideOtherApps, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-n", NewRequest, None),
        KeyBinding::new("cmd-shift-n", NewFolder, None),
        KeyBinding::new("cmd-shift-i", ImportCurl, None),
        KeyBinding::new("cmd-shift-o", ImportOpenApi, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("f2", RenameItem, None),
        KeyBinding::new("cmd-d", DuplicateItem, Some("Sidebar")),
        KeyBinding::new("cmd-backspace", DeleteItem, Some("Sidebar")),
        KeyBinding::new("up", SelectPrev, Some("Sidebar")),
        KeyBinding::new("down", SelectNext, Some("Sidebar")),
        KeyBinding::new("enter", OpenSelected, Some("Sidebar")),
        KeyBinding::new("left", CollapseSelected, Some("Sidebar")),
        KeyBinding::new("right", ExpandSelected, Some("Sidebar")),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("cmd-}", NextTab, None),
        KeyBinding::new("cmd-{", PrevTab, None),
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-shift-[", PrevTab, None),
        KeyBinding::new("cmd-p", QuickOpen, None),
        KeyBinding::new("cmd-1", SelectTab1, None),
        KeyBinding::new("cmd-2", SelectTab2, None),
        KeyBinding::new("cmd-3", SelectTab3, None),
        KeyBinding::new("cmd-4", SelectTab4, None),
        KeyBinding::new("cmd-5", SelectTab5, None),
        KeyBinding::new("cmd-6", SelectTab6, None),
        KeyBinding::new("cmd-7", SelectTab7, None),
        KeyBinding::new("cmd-8", SelectTab8, None),
        KeyBinding::new("cmd-9", SelectTab9, None),
    ]);

    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| {
        cx.defer(|cx| {
            if let Some(window) = cx.active_window() {
                window.update(cx, |_, window, _| window.minimize_window()).ok();
            }
        })
    });
    cx.on_action(|_: &Zoom, cx| {
        cx.defer(|cx| {
            if let Some(window) = cx.active_window() {
                window.update(cx, |_, window, _| window.zoom_window()).ok();
            }
        })
    });

    set_menus(cx);
}

fn set_menus(cx: &mut App) {
    cx.set_menus([
        Menu::new("slopman").items([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide slopman", HideApp),
            MenuItem::action("Hide Others", HideOtherApps),
            MenuItem::action("Show All", ShowAllApps),
            MenuItem::separator(),
            MenuItem::action("Quit slopman", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Request", NewRequest),
            MenuItem::action("New Folder", NewFolder),
            MenuItem::action("Import cURL…", ImportCurl),
            MenuItem::action("Import OpenAPI…", ImportOpenApi),
            MenuItem::separator(),
            MenuItem::action("Rename", RenameItem),
            MenuItem::action("Duplicate", DuplicateItem),
            MenuItem::separator(),
            MenuItem::action("Quick Open…", QuickOpen),
            MenuItem::separator(),
            MenuItem::action("Close Tab", CloseTab),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Toggle Sidebar", ToggleSidebar),
            MenuItem::separator(),
            MenuItem::action("Next Tab", NextTab),
            MenuItem::action("Previous Tab", PrevTab),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
        ]),
    ]);
}
