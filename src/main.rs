#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use gpui_kit::{
    px, size, AnyWindowHandle, App, AppContext, Bounds, KeyBinding, Menu, MenuItem,
    TitlebarOptions, WeakEntity, WindowBounds, WindowOptions,
};
use postman_gpui::{
    app::{PostmanApp, Quit},
    assets::fonts::{
        load_embedded_fonts, runtime_asset_application, schedule_runtime_asset_exit,
        verify_embedded_fonts,
    },
};

fn main() {
    let verify_runtime_assets = std::env::args_os()
        .any(|argument| argument == std::ffi::OsStr::new("--verify-runtime-assets"));

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("postman_gpui=info")),
        )
        .with_target(true)
        .init();

    let application = if verify_runtime_assets {
        runtime_asset_application()
    } else {
        gpui_kit::application().with_assets(postman_gpui::assets::KitAssets)
    };

    application.run(move |cx: &mut App| {
        load_embedded_fonts(cx).expect("failed to load embedded application fonts");
        if verify_runtime_assets {
            verify_embedded_fonts(cx).expect("failed to verify embedded application fonts");
            tracing::info!("embedded runtime assets verified");
            schedule_runtime_asset_exit(cx);
            return;
        }
        postman_gpui::ui::kit::init(cx);
        if let Some(dirs) = directories::BaseDirs::new() {
            postman_gpui::app::http_layout::HttpLayoutPreferences::init(
                dirs.data_local_dir()
                    .join("postman-gpui")
                    .join("http-layout.json"),
                cx,
            );
            postman_gpui::app::appearance::Appearance::init(
                dirs.data_local_dir()
                    .join("postman-gpui")
                    .join("appearance.json"),
                cx,
            );
        }

        // 激活应用（使菜单栏在前台显示）
        cx.activate(true);

        // 绑定快捷键 Cmd-Q (macOS) / Ctrl-Q (其他平台)
        #[cfg(target_os = "macos")]
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        #[cfg(not(target_os = "macos"))]
        cx.bind_keys([KeyBinding::new("ctrl-q", Quit, None)]);

        // 设置应用菜单
        cx.set_menus([Menu::new("Postman GPUI").items([
            // MenuItem::action("About Postman GPUI", Quit), // 可以后续替换为 About 动作
            // MenuItem::separator(),
            // #[cfg(target_os = "macos")]
            // MenuItem::action("Hide Postman GPUI", Quit), // 可以后续替换为 Hide 动作
            // #[cfg(target_os = "macos")]
            // MenuItem::separator(),
            MenuItem::action("Quit Postman GPUI", Quit),
        ])]);

        let bounds = Bounds::centered(None, size(px(1480.), px(980.)), cx);
        let option = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Postman GPUI".into()),
                ..gpui_kit::component::TitleBar::title_bar_options()
            }),
            app_id: Some("postman-gpui".into()),
            window_min_size: Some(size(px(768.), px(600.))),
            ..gpui_kit::component::TitleBar::window_options()
        };

        let opening = gpui_kit::open_window(option, cx, |window, cx| {
            cx.new(|cx| PostmanApp::new(window, cx))
        });
        cx.spawn(async move |cx| {
            let (window_handle, view) = match opening.await {
                Ok(window) => window,
                Err(error) => {
                    tracing::error!("Failed to open window: {error:#}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            cx.update(|cx| {
                register_quit_handler(window_handle, view.downgrade(), cx);
                if !cfg!(test) && std::env::var_os("POSTMAN_GPUI_DISABLE_UPDATES").is_none() {
                    view.update(cx, |app, cx| app.start_update_checks(cx));
                }
            });
            // Kit resolves the task after the first draw. Only then acknowledge the update.
            #[cfg(unix)]
            if let Err(error) = postman_gpui::updater::confirm_startup() {
                tracing::error!("Could not confirm update startup: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
}

fn register_quit_handler(
    window_handle: AnyWindowHandle,
    owner: WeakEntity<PostmanApp>,
    cx: &mut App,
) {
    cx.on_action(move |_: &Quit, cx| {
        // The global fallback can run while GPUI is still dispatching in this window.
        // Wait for that borrow to end before starting the unsaved-document checks.
        let owner = owner.clone();
        cx.defer(move |cx| {
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = owner.update(cx, |view, cx| view.request_quit(window, cx));
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{test::TestWindowExt, TestAppContext, VisualTestContext};
    use postman_gpui::app::WorkspaceViewModel;
    use std::path::Path;

    #[gpui_kit::test]
    fn menu_quit_after_opening_another_flow_from_a_focused_editor(cx: &mut TestAppContext) {
        let opening = cx.update(|cx| {
            load_embedded_fonts(cx).unwrap();
            postman_gpui::ui::kit::init(cx);
            cx.set_reduce_motion(true);
            let model = cx.new(|_| WorkspaceViewModel::new());
            gpui_kit::open_window(WindowOptions::default(), cx, move |w, cx| {
                cx.new(|cx| PostmanApp::with_view_model(model, w, cx))
            })
        });
        let (handle, view) = cx.foreground_executor().block_test(opening).unwrap();
        cx.update(|cx| register_quit_handler(handle, view.downgrade(), cx));
        let mut win = VisualTestContext::from_window(handle, cx);
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/flows/v2");
        win.run_until_parked();
        win.update(|w, cx| {
            w.activate_window();
            w.click("nav-flows", cx);
            w.click("flow-open", cx);
        });
        win.simulate_path_prompt_response(|_| Some(vec![fixtures.join("echo-chain.http.yml")]));
        win.run_until_parked();
        win.update(|w, cx| {
            w.click("flow-step-name", cx);
            w.input(" edited", cx);
            w.press("secondary-o", cx);
        });
        win.simulate_path_prompt_response(|_| Some(vec![fixtures.join("poll-status.http.yml")]));
        win.run_until_parked();
        assert!(win.debug_bounds("flow-row-2").is_some());

        cx.update(|cx| {
            assert_eq!(cx.active_window(), Some(handle));
            cx.dispatch_action(&Quit);
        });
        win.run_until_parked();
        assert!(win.debug_bounds("flow-close-dialog").is_some());
        win.update(|w, cx| w.click("flow-close-cancel", cx));
        win.run_until_parked();
        assert!(win.debug_bounds("flow-close-dialog").is_none());
        assert!(win.debug_bounds("flow-row-1").is_some());
        assert!(win.debug_bounds("flow-row-2").is_some());
    }
}
