use super::super::super::tests::{click, settle, setup};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{TestAppContext, VisualTestContext};
fn choose(cx: &mut VisualTestContext, button: &'static str, path: &std::path::Path) {
    settle(cx);
    click(cx, button);
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| Some(vec![path.to_owned()]));
    settle(cx);
}
#[gpui_kit::test]
fn conceal_refreshes_both_result_tabs(cx: &mut TestAppContext) {
    let mut server = mockito::Server::new();
    let _mock = server
        .mock("GET", "/")
        .with_status(200)
        .with_body("{}")
        .create();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reveal.yaml");
    std::fs::write(&path, format!(r#"schema_version: 2
flow:
  name: Reveal tabs
  inputs: [{{name: credential, default: review-input-secret, sensitive: true}}]
  steps:
    - {{id: fetch, kind: http, method: GET, url: '{}/', headers: [{{name: Authorization, value: {{input: credential}}}}]}}
  outputs: [{{name: value, value: {{input: credential}}}}]
"#, server.url())).unwrap();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    let console = flows.read_with(cx, |v, _| v.console.clone());
    click(cx, "nav-flows");
    choose(cx, "flow-open", &path);
    click(cx, "flow-run");
    settle(cx);
    click(cx, "console-maximize");
    click(cx, "console-tab-steps");
    click(cx, "result-row-0");
    click(cx, "result-row-0");
    click(cx, "result-show-sensitive");
    settle(cx);
    console.read_with(cx, |v, cx| {
        let inspector = v.current().unwrap().inspector.as_ref().unwrap();
        assert!(inspector.editors[0]
            .read(cx)
            .value()
            .contains("review-input-secret"));
    });
    click(cx, "console-tab-outputs");
    click(cx, "result-row-0");
    click(cx, "result-show-sensitive");
    click(cx, "console-tab-steps");
    settle(cx);
    cx.update(|w, _| assert_eq!(w.find("result-show-sensitive").checked(), Some(false)));
    console.read_with(cx, |v, cx| {
        let inspector = v.current().unwrap().inspector.as_ref().unwrap();
        assert!(
            !inspector.editors[0]
                .read(cx)
                .value()
                .contains("review-input-secret"),
            "Steps still renders original secret after global reveal is disabled in Outputs"
        );
    });
}
