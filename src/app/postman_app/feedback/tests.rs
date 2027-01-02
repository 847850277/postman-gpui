use super::*;
use crate::app::{PostmanApp, WorkspaceViewModel};
use gpui_kit::{
    component::ThemeMode, px, size, test::TestWindowExt, TestAppContext, VisualTestContext,
    WindowOptions,
};

#[test]
fn system_info_contains_only_build_version_os_and_arch() {
    assert_eq!(
        system_info(),
        format!(
            "Version: {} · OS: {} · Arch: {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    );
}

#[test]
fn bug_report_encodes_markdown_and_only_prefills_the_allowlisted_fields() {
    let url = bug_report_url();
    let (base, query) = url.split_once('?').unwrap();
    assert_eq!(base, "https://github.com/847850277/postman-gpui/issues/new");
    assert!(query.starts_with("labels=bug&body=%23%23+What+happened%3F%0A"));
    assert!(query.contains("+%C2%B7+OS%3A+"));
    assert!(!query.contains(['#', ' ', '\n']));

    let fields = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect::<Vec<_>>();
    let body = [
        "## What happened?",
        "## Steps to reproduce",
        "## Expected behavior",
        "## System info",
    ]
    .join("\n\n\n");
    assert_eq!(
        fields,
        [
            ("labels".to_owned(), "bug".to_owned()),
            ("body".to_owned(), format!("{body}\n\n{}", system_info())),
        ]
    );
}

#[test]
fn ideas_link_only_selects_the_discussion_category() {
    assert_eq!(
        IDEAS_URL,
        "https://github.com/847850277/postman-gpui/discussions/new?category=ideas"
    );
}

fn host(cx: &mut TestAppContext) -> VisualTestContext {
    let model = cx.update(|cx| {
        crate::assets::fonts::load_embedded_fonts(cx).unwrap();
        crate::ui::kit::init(cx);
        cx.set_reduce_motion(true);
        cx.new(|_| {
            let mut model = WorkspaceViewModel::new();
            let draft = model.active_request_mut().unwrap();
            draft.set_url("https://private.example.test/account?key=secret");
            draft.set_bearer_token("private-token");
            draft.upsert_header("Cookie", "session=private-session");
            draft.set_body("private payload");
            model
        })
    });
    let (handle, _) =
        crate::ui::kit::open_test_window(cx, WindowOptions::default(), move |w, cx| {
            cx.new(|cx| PostmanApp::with_view_model(model, w, cx))
        });
    let win = VisualTestContext::from_window(handle, cx);
    win.run_until_parked();
    win
}

fn click(win: &mut VisualTestContext, id: &'static str) {
    win.update(|w, cx| w.click(id, cx));
    win.run_until_parked();
}

#[gpui_kit::test]
fn status_bar_keeps_feedback_next_to_updates_across_views(cx: &mut TestAppContext) {
    let mut win = host(cx);
    let handle = win.update(|w, _| w.window_handle());
    for (width, height, mode) in [
        (768., 600., ThemeMode::Light),
        (1440., 960., ThemeMode::Dark),
    ] {
        win.update(|_, cx| crate::ui::theme::apply(mode, cx));
        win.simulate_window_resize(handle, size(px(width), px(height)));
        for (route, screen) in [
            ("nav-home", "home-screen"),
            ("nav-http", "url-input"),
            ("nav-flows", "flows-screen"),
        ] {
            click(&mut win, route);
            assert!(win.debug_bounds(screen).is_some());
            let bar = win.debug_bounds("status-bar").unwrap();
            let button = win.debug_bounds("feedback-button").unwrap();
            let updates = win.debug_bounds("check-updates").unwrap();
            assert_eq!(bar.size.height, px(30.));
            assert!(button.is_contained_within(&bar) && updates.is_contained_within(&bar));
            assert!(button.right() < updates.left());
            assert_eq!(button.size.height, updates.size.height);
            win.update(|w, _| assert_eq!(w.find("feedback-button").label(), Some("Feedback")));
            assert!(win.debug_bounds("feedback-dialog").is_none());

            click(&mut win, "feedback-button");
            let dialog = win.debug_bounds("dialog-0").unwrap();
            assert!(dialog.is_contained_within(&win.debug_bounds("main-container").unwrap()));
            assert!(win.debug_bounds("feedback-dialog").is_some());
            win.update(|w, _| {
                for (id, label) in [
                    ("feedback-report-bug", "Report a bug"),
                    ("feedback-share-idea", "Share feedback / feature idea"),
                    ("feedback-copy-system-info", "Copy system info"),
                ] {
                    let control = w.find(id);
                    assert_eq!(control.label(), Some(label));
                    assert!(control.visible() && control.bounds().is_contained_within(&dialog));
                }
            });
            win.simulate_keystrokes("escape");
            assert!(win.debug_bounds("feedback-dialog").is_none());
        }
    }
    assert!(win.opened_url().is_none());
    assert!(win.read_from_clipboard().is_none());
}

#[gpui_kit::test]
fn feedback_does_not_stack_with_updates_or_shortcut_help(cx: &mut TestAppContext) {
    let mut win = host(cx);
    click(&mut win, "check-updates");
    win.update(open);
    win.run_until_parked();
    assert!(win.debug_bounds("update-dialog").is_some());
    assert!(win.debug_bounds("feedback-dialog").is_none());
    win.simulate_keystrokes("escape");

    click(&mut win, "feedback-button");
    win.simulate_keystrokes("ctrl-/");
    assert!(win.debug_bounds("feedback-dialog").is_some());
    assert!(win.debug_bounds("shortcut-help-dialog").is_none());
    win.simulate_keystrokes("escape ctrl-/");
    assert!(win.debug_bounds("shortcut-help-dialog").is_some());
}

#[gpui_kit::test]
fn feedback_actions_open_only_the_requested_github_forms(cx: &mut TestAppContext) {
    let mut win = host(cx);
    click(&mut win, "nav-http");
    click(&mut win, "feedback-button");
    assert!(win.opened_url().is_none());
    click(&mut win, "feedback-report-bug");
    assert_eq!(win.opened_url(), Some(bug_report_url()));
    click(&mut win, "feedback-share-idea");
    assert_eq!(win.opened_url().as_deref(), Some(IDEAS_URL));
    assert!(win.read_from_clipboard().is_none());
}

#[gpui_kit::test]
fn copy_writes_only_system_info_and_restarts_the_confirmation_timeout(cx: &mut TestAppContext) {
    let mut win = host(cx);
    let copy = "feedback-copy-system-info";
    click(&mut win, "nav-http");
    click(&mut win, "feedback-button");
    for _ in 0..2 {
        win.write_to_clipboard(ClipboardItem::new_string("previous contents".into()));
        click(&mut win, copy);
        assert_eq!(
            win.read_from_clipboard().unwrap().text(),
            Some(system_info())
        );
        win.executor().advance_clock(Duration::from_millis(1200));
        win.run_until_parked();
        win.update(|w, _| assert_eq!(w.find(copy).label(), Some("Copied")));
    }
    win.executor().advance_clock(Duration::from_secs(1));
    win.run_until_parked();
    win.update(|w, _| assert_eq!(w.find(copy).label(), Some("Copy system info")));
    assert!(win.opened_url().is_none());
}
