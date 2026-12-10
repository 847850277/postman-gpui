use super::results::inspected_document;
use super::*;
use serde_json::json;

#[gpui_kit::test]
fn native_steps_values_outputs_keyboard_copy_and_rerun(cx: &mut TestAppContext) {
    let mut server = mockito::Server::new();
    let payload = json!({"zero":0,"flag":false,"empty":"","nested":{"password":"native-SYNTH","safe":[null,1]},"literal":"[REDACTED]"});
    let mock = server
        .mock("GET", "/result")
        .with_status(200)
        .with_body(payload.to_string())
        .expect(2)
        .create();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    click(cx, "nav-flows");
    let id = install(
        &flows,
        inspected_document(&format!("{}/result", server.url())),
        cx,
    );
    click(cx, "flow-run");
    settle(cx);
    assert_eq!(status(&flows, id, cx), Some(Status::Succeeded));
    click(cx, "console-tab-steps");
    settle(cx);
    click(cx, "console-maximize");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx); // request
    click(cx, "result-row-1");
    settle(cx); // extraction (after check)
    press(cx, "secondary-a");
    press(cx, "secondary-c");
    let editor_copy = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(!editor_copy.contains("native-SYNTH"));
    assert!(serde_json::from_str::<serde_json::Value>(&editor_copy).is_ok());
    click(cx, "result-copy-value");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(!copied.contains("native-SYNTH"));
    let value: serde_json::Value = serde_json::from_str(&copied).unwrap();
    assert_eq!(value["zero"], json!(0));
    assert_eq!(value["flag"], json!(false));
    press(cx, "escape");
    settle(cx);
    click(cx, "console-tab-outputs");
    settle(cx);
    click(cx, "console-copy");
    let all = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&all).unwrap()["result"],
        value
    );
    click(cx, "result-row-0");
    settle(cx);
    click(cx, "result-copy-value");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        copied
    );
    click(cx, "console-tab-steps");
    settle(cx); // restores request scope
    click(cx, "result-back");
    settle(cx); // root
    click(cx, "result-row-0");
    settle(cx);
    click(cx, "result-row-0"); // select the check before keyboard navigation
    press(cx, "down");
    press(cx, "enter");
    settle(cx);
    click(cx, "result-copy-value");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        copied
    );
    click(cx, "flow-run");
    settle(cx);
    click(cx, "console-tab-steps");
    settle(cx);
    click(cx, "result-row-0");
    settle(cx); // selection reset to root on rerun
    mock.assert();
}

#[gpui_kit::test]
fn native_nested_iterations_expose_failures_with_distinct_paths(cx: &mut TestAppContext) {
    let mut server = mockito::Server::new();
    let mock = server
        .mock("GET", "/")
        .with_status(503)
        .with_body("{}")
        .expect(4)
        .create();
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |v, _| v.flows.clone());
    click(cx, "nav-flows");
    let source = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/crates/postman-flow/tests/fixtures/inspection-nested.http.yml"
    ))
    .replace("https://example.test", &server.url());
    let id = install(&flows, parse_flow_yaml(&source).unwrap(), cx);
    click(cx, "flow-run");
    settle(cx);
    assert_eq!(status(&flows, id, cx), Some(Status::Succeeded));
    click(cx, "console-maximize");
    click(cx, "console-tab-steps");
    settle(cx);
    // outer -> iteration 1 -> inner -> iteration 1 -> failed request -> actual failed check.
    for _ in 0..5 {
        click(cx, "result-row-0");
        settle(cx);
    }
    cx.update(|w, _| {
        let row = w.find("result-row-0");
        let label = row.label().unwrap();
        assert!(
            label.contains("Failed") && label.contains("Actual 503"),
            "{label}"
        );
    });
    for _ in 0..4 {
        press(cx, "escape");
        settle(cx);
    }
    click(cx, "result-row-2");
    settle(cx); // outer iteration 3, separate invocation
    click(cx, "result-row-0");
    settle(cx); // inner
    flows.read_with(cx, |v, _| {
        let nodes = &v.execution.runs[&id].results.nodes;
        assert!(nodes
            .iter()
            .any(|n| n.path == "outer / Iteration 3 / inner / Iteration 2 / fetch"));
    });
    mock.assert();
}
