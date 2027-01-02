use super::super::document::{HttpDraft, InputDraft, Snapshot};
use super::super::tests::{add, click, create, press, replace, settle, setup};
use super::*;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    point, px, ClipboardItem, Entity, Modifiers, ScrollDelta, ScrollEvent, SharedString,
    TestAppContext, TouchPhase, VisualTestContext,
};
use postman_flow::{HttpRequestTemplate, HttpStepDefinition, TextTemplate};

fn status(flows: &Entity<FlowsView>, cx: &mut VisualTestContext) -> &'static str {
    flows.read_with(cx, |v, cx| v.console.read(cx).check_label())
}
fn logs(cx: &mut VisualTestContext) -> String {
    click(cx, "console-copy");
    cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
}
fn install(flows: &Entity<FlowsView>, doc: impl Into<Snapshot>, cx: &mut VisualTestContext) {
    cx.update(|w, cx| {
        flows.update(cx, |v, cx| {
            v.library.insert(doc);
            v.sync_fields(w, cx);
            v.sync_picker(w, cx);
            cx.notify();
        })
    });
    settle(cx);
}
fn fixture() -> HttpDraft {
    let mut doc = HttpDraft::new("Validation fixture");
    doc.steps.push(HttpStepDefinition::new(
        "request-1",
        "Request",
        HttpRequestTemplate::new(
            crate::models::HttpMethod::GET,
            TextTemplate::literal("http://127.0.0.1:1/no-network"),
        ),
    ));
    doc
}
fn source(cx: &mut VisualTestContext, id: &'static str, text: &str) {
    for _ in 0..5 {
        let panel = cx.debug_bounds("flow-inspector-scroll").unwrap();
        let field = cx.debug_bounds(id).unwrap();
        if field.top() >= panel.top() && field.bottom() <= panel.bottom() {
            break;
        }
        cx.simulate_event(ScrollEvent {
            position: panel.origin + point(px(16.), px(4.)),
            delta: ScrollDelta::Pixels(point(px(0.), panel.center().y - field.center().y)),
            modifiers: Modifiers::none(),
            source: gpui_kit::ScrollSource::Pointer,
            touch_phase: TouchPhase::Moved,
        });
        settle(cx);
    }
    let b = cx.debug_bounds(id).unwrap();
    cx.simulate_click(b.origin + point(px(12.), px(12.)), Modifiers::none());
    press(cx, "secondary-a");
    cx.write_to_clipboard(ClipboardItem::new_string(text.into()));
    press(
        cx,
        if text.is_empty() {
            "backspace"
        } else {
            "secondary-v"
        },
    );
    settle(cx);
}
fn locate_first(flows: &Entity<FlowsView>, cx: &mut VisualTestContext) {
    let id = flows.read_with(cx, |v, cx| v.console.read(cx).diagnostics()[0].0);
    cx.update(|w, cx| w.click(SharedString::from(format!("console-diagnostic-{id}")), cx));
    settle(cx);
}
fn preview(
    flows: &Entity<FlowsView>,
    cx: &mut VisualTestContext,
) -> Entity<super::super::yaml::YamlPreview> {
    flows.read_with(cx, |v, _| {
        v.previews[&v.library.active().unwrap().id()].clone()
    })
}

#[gpui_kit::test]
fn check_entry_points_validate_focused_edits_and_track_document_freshness(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    create(cx, "Check boundaries");
    assert_eq!(status(&flows, cx), "Not checked");
    click(cx, "flow-check");
    assert_eq!(status(&flows, cx), "Check failed");
    assert!(logs(cx).contains("EmptyFlow · flow.steps"));
    add(cx);
    replace(cx, "flow-step-url", "http://127.0.0.1:1/no-network");
    click(cx, "flow-check");
    assert_eq!(status(&flows, cx), "Check passed");
    click(cx, "flow-checks-tab");
    click(cx, "flow-request-tab");
    click(cx, "nav-http");
    click(cx, "nav-flows");
    assert_eq!(status(&flows, cx), "Check passed");
    replace(cx, "flow-step-name", "");
    assert_eq!(status(&flows, cx), "Check stale");
    replace(cx, "console-command", " CHECK ");
    press(cx, "enter");
    settle(cx);
    assert_eq!(status(&flows, cx), "Check failed");
    assert!(logs(cx).contains("InvalidName · flow.steps[0].name (step request-1)"));
    create(cx, "Second");
    assert_eq!(status(&flows, cx), "Not checked");
    click(cx, "flow-row-1");
    assert_eq!(status(&flows, cx), "Check failed");
    app.read_with(cx, |a, cx| {
        assert_eq!(a.view_model.read(cx).in_flight_count(), 0)
    });
}

#[gpui_kit::test]
fn hidden_drafts_block_check_and_yaml_and_diagnostics_restore_the_editing_surface(
    cx: &mut TestAppContext,
) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    install(&flows, fixture(), cx);
    click(cx, "flow-yaml-tab");
    let yaml = preview(&flows, cx);
    let applied = yaml.read_with(cx, |v, _| v.source.clone());
    click(cx, "flow-canvas-tab");
    settle(cx);
    source(cx, "flow-body-source", "{broken");
    flows.read_with(cx, |v, cx| {
        assert!(
            !v.draft_issues(v.library.active().unwrap().id(), cx)
                .is_empty(),
            "body edit must reach retained textarea"
        )
    });
    add(cx);
    replace(cx, "flow-step-url", "http://127.0.0.1:1/also-offline");
    click(cx, "flow-check");
    assert_eq!(status(&flows, cx), "Check failed");
    assert!(logs(cx).contains("UnappliedDraft · step request-1 · request.body"));
    click(cx, "flow-yaml-tab");
    yaml.read_with(cx, |v, _| {
        assert!(!v.current);
        assert_eq!(v.source, applied);
        assert!(v.status.contains("Last applied document"));
    });
    cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()));
    click(cx, "flow-yaml-copy");
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().unwrap(),
        "sentinel"
    );
    click(cx, "console-maximize");
    locate_first(&flows, cx);
    assert!(cx.debug_bounds("flow-inspector").is_some());
    assert!(cx.debug_bounds("flow-yaml").is_none());
    // The diagnostic restores and reveals the original textarea; no blur is needed to apply it.
    source(cx, "flow-body-source", "");
    assert_eq!(status(&flows, cx), "Check stale");
    click(cx, "flow-check");
    assert_eq!(status(&flows, cx), "Check passed");
    click(cx, "flow-yaml-tab");
    assert!(yaml.read_with(cx, |v, _| v.current));
}

#[gpui_kit::test]
fn yaml_is_readonly_roundtrips_full_documents_and_isolates_flow_editor_state(
    cx: &mut TestAppContext,
) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    let source = include_str!(
        "../../../../../crates/postman-flow/examples/flows/httpbingo_catalog.http.yml"
    )
    .replace(
        "  inputs:",
        "  inputs:\n    - {name: explicit_secret, sensitive: true, default: document-value}",
    );
    let doc = Snapshot::parse(&source).unwrap();
    install(&flows, doc.clone(), cx);
    let rev = flows.read_with(cx, |v, _| v.library.active().unwrap().revision());
    click(cx, "flow-yaml-tab");
    let yaml = preview(&flows, cx);
    click(cx, "flow-yaml-copy");
    let copied = cx.read_from_clipboard().unwrap().text().unwrap();
    assert!(!copied.contains("document-value"));
    assert!(copied.contains("[REDACTED]"));
    let copied_doc = Snapshot::parse(&copied).unwrap();
    assert_eq!(copied_doc.rows(), doc.rows());
    copied_doc.compile(&Default::default()).unwrap();
    let editor = yaml.read_with(cx, |v, _| v.editor.clone());
    cx.update(|w, cx| editor.focus_handle(cx).focus(w, cx));
    press(cx, "secondary-a");
    cx.simulate_input("must not replace YAML");
    cx.write_to_clipboard(ClipboardItem::new_string("must not paste into YAML".into()));
    press(cx, "secondary-v");
    press(cx, "backspace");
    assert_eq!(editor.read_with(cx, |v, _| v.value().to_string()), copied);
    let selection = editor.read_with(cx, |v, _| v.selected_range());
    click(cx, "flow-canvas-tab");
    click(cx, "flow-yaml-tab");
    assert_eq!(editor.read_with(cx, |v, _| v.selected_range()), selection);
    create(cx, "Second flow");
    click(cx, "flow-yaml-copy");
    assert!(cx
        .read_from_clipboard()
        .unwrap()
        .text()
        .unwrap()
        .contains("Second flow"));
    click(cx, "flow-row-1");
    assert_eq!(preview(&flows, cx), yaml);
    assert_eq!(editor.read_with(cx, |v, _| v.selected_range()), selection);
    flows.read_with(cx, |v, _| {
        assert_eq!(v.library.active().unwrap().snapshot(), &doc);
        assert_eq!(v.library.active().unwrap().revision(), rev);
    });
    click(cx, "flow-canvas-tab");
    assert!(!flows.read_with(cx, |v, _| v.yaml_open));
}

#[gpui_kit::test]
fn stale_diagnostics_do_not_retarget_after_structural_edits(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    let mut doc = fixture();
    doc.steps[0].request.url = TextTemplate::literal("");
    install(&flows, doc, cx);
    click(cx, "flow-check");
    add(cx);
    click(cx, "flow-move-step-up");
    let selected = flows.read_with(cx, |v, _| {
        v.library.active().unwrap().selected().unwrap().id.clone()
    });
    locate_first(&flows, cx);
    flows.read_with(cx, |v, _| {
        assert_eq!(v.library.active().unwrap().selected().unwrap().id, selected)
    });
    click(cx, "flow-node-1-request-1");
    click(cx, "flow-remove-step");
    click(cx, "flow-remove-confirm");
    settle(cx);
    locate_first(&flows, cx);
    flows.read_with(cx, |v, _| {
        assert_eq!(v.library.active().unwrap().selected().unwrap().id, selected)
    });
}

#[gpui_kit::test]
fn catalog_diagnostics_reveal_the_readonly_owner_with_keyboard_navigation(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    let doc = Snapshot::parse(
        r#"schema_version: 2
apis:
  broken:
    request: {method: GET, url: {input: undeclared}}
flow:
  name: Test
  steps:
    - {id: before, kind: http, method: GET, url: 'https://example.test'}
    - {id: catalog, kind: http, api: broken}
"#,
    )
    .unwrap();
    install(&flows, doc, cx);
    click(cx, "flow-check");
    assert!(logs(cx).contains("api broken"));
    click(cx, "flow-yaml-tab");
    click(cx, "console-command");
    press(cx, "shift-tab");
    press(cx, "enter");
    settle(cx);
    assert!(!flows.read_with(cx, |v, _| v.yaml_open));
    assert!(cx.debug_bounds("flow-yaml-editor").is_some());
    flows.read_with(cx, |v, _| {
        assert_eq!(v.library.active().unwrap().selected_id(), Some("catalog"))
    });
    let owner = "collect-items";
    let nested = Snapshot::parse(
        &include_str!("../../../../../crates/postman-flow/examples/flows/httpbingo_loops.http.yml")
            .replacen("input: item", "input: missing", 1),
    )
    .unwrap();
    install(&flows, nested, cx);
    click(cx, "flow-check");
    click(cx, "flow-yaml-tab");
    locate_first(&flows, cx);
    assert!(cx.debug_bounds("flow-yaml-editor").is_some());
    flows.read_with(cx, |v, _| {
        assert_eq!(v.library.active().unwrap().selected_id(), Some(owner))
    });
}

#[gpui_kit::test]
fn check_keeps_a_complete_report_beyond_the_normal_log_history_cap(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    let mut doc = fixture();
    let template = doc.steps[0].clone();
    doc.steps = (0..520)
        .map(|index| {
            let mut step = template.clone();
            step.id = format!("step-{index}");
            step.name.clear();
            step
        })
        .collect();
    install(&flows, doc, cx);
    click(cx, "flow-check");
    let report = logs(cx);
    assert_eq!(report.matches("InvalidName · ").count(), 520);
    assert!(report.contains("flow.steps[0].name"));
    assert!(report.contains("flow.steps[519].name"));
    assert_eq!(status(&flows, cx), "Check failed");
}

#[gpui_kit::test]
fn deep_input_is_rejected_by_the_shared_compiler_before_execution(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    let mut doc = fixture();
    let mut value = serde_json::Value::Null;
    for _ in 0..100 {
        value = serde_json::json!([value]);
    }
    doc.inputs.push(InputDraft::with_default("deep", value));
    install(&flows, doc, cx);
    click(cx, "flow-check");
    assert_eq!(status(&flows, cx), "Check failed");
    assert!(flows.read_with(cx, |v, _| v.execution.runs.is_empty()));
}

#[gpui_kit::test]
fn v2_url_diagnostic_focuses_the_blank_request(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    create(cx, "Draft");
    add(cx);
    click(cx, "flow-check");
    assert!(logs(cx).contains("flow.steps[0].url"));
    locate_first(&flows, cx);
    cx.update(|w, cx| {
        let inspector = flows.read(cx).inspector().unwrap().read(cx);
        assert!(inspector.url().focus_handle(cx).is_focused(w));
    });
}

#[gpui_kit::test]
fn readonly_step_copy_tracks_unapplied_edits_in_other_editors(cx: &mut TestAppContext) {
    let (app, cx) = setup(cx);
    let flows = app.read_with(cx, |a, _| a.flows.clone());
    click(cx, "nav-flows");
    let yaml = "schema_version: 2\nflow:\n  name: Mixed\n  steps:\n    - {id: fetch, kind: http, method: GET, url: https://example.test}\n    - {id: read, kind: sql, sql: SELECT 1}\n";
    install(&flows, Snapshot::parse(yaml).unwrap(), cx);
    click(cx, "flow-node-1-read");
    settle(cx);
    click(cx, "flow-yaml-copy");
    assert!(cx
        .read_from_clipboard()
        .unwrap()
        .text()
        .unwrap()
        .contains("SELECT 1"));

    click(cx, "flow-node-1-fetch");
    settle(cx);
    source(cx, "flow-body-source", "{invalid");
    click(cx, "flow-node-1-read");
    settle(cx);
    cx.write_to_clipboard(ClipboardItem::new_string("unchanged".into()));
    click(cx, "flow-yaml-copy");
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().unwrap(),
        "unchanged"
    );

    click(cx, "flow-node-1-fetch");
    settle(cx);
    source(cx, "flow-body-source", "");
    click(cx, "flow-node-1-read");
    settle(cx);
    click(cx, "flow-yaml-copy");
    assert!(cx
        .read_from_clipboard()
        .unwrap()
        .text()
        .unwrap()
        .contains("SELECT 1"));

    // An input draft changes the pending state without changing the selected step.
    click(cx, "flow-inputs");
    click(cx, "flow-input-add");
    click(cx, "flow-inputs-back");
    settle(cx);
    cx.write_to_clipboard(ClipboardItem::new_string("blocked".into()));
    click(cx, "flow-yaml-copy");
    assert_eq!(cx.read_from_clipboard().unwrap().text().unwrap(), "blocked");
}
