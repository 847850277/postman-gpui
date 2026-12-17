//! Shared GPUI Kit initialization for application windows and native UI tests.

use gpui_kit::component::ThemeMode;
use gpui_kit::App;

/// Call once after registering the application's embedded fonts and before opening windows.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    // Preserve the application's Control aliases alongside Kit's platform-native shortcuts.
    // Limit these bindings to request editors; Select's search fields keep Kit's defaults.
    use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
    for context in [
        "RequestUrl > Input",
        "HeaderInput > Input",
        "TableCellInput > Input",
        "RequestTextInput > Input",
    ] {
        cx.bind_keys([
            gpui_kit::KeyBinding::new("ctrl-a", SelectAll, Some(context)),
            gpui_kit::KeyBinding::new("ctrl-c", Copy, Some(context)),
            gpui_kit::KeyBinding::new("ctrl-x", Cut, Some(context)),
            gpui_kit::KeyBinding::new("ctrl-v", Paste, Some(context)),
            gpui_kit::KeyBinding::new("ctrl-z", Undo, Some(context)),
            gpui_kit::KeyBinding::new("ctrl-y", Redo, Some(context)),
            gpui_kit::KeyBinding::new("ctrl-shift-z", Redo, Some(context)),
        ]);
    }
    super::theme::apply(ThemeMode::Light, cx);
}

/// Drive Kit's async window task with the test scheduler outside the App borrow.
#[cfg(test)]
#[track_caller]
pub(crate) fn open_test_window<V: gpui_kit::Render>(
    cx: &mut gpui_kit::TestAppContext,
    options: gpui_kit::WindowOptions,
    build: impl FnOnce(&mut gpui_kit::Window, &mut App) -> gpui_kit::Entity<V> + 'static,
) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<V>) {
    let opening = cx.update(|cx| gpui_kit::open_window(options, cx, build));
    cx.foreground_executor()
        .block_test(opening)
        .expect("failed to open test window")
}
