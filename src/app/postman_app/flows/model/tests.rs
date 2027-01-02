use super::*;
use postman_flow::{
    parse_flow_yaml, write_flow_yaml, ConditionExpr, FlowDocument, JsonTemplate,
    RequestOptionOverrides,
};

fn legacy(draft: &FlowDraft) -> &FlowDocument {
    let Snapshot::Legacy(doc) = draft.snapshot() else {
        panic!("expected the original v1 document")
    };
    doc
}

#[test]
fn failed_source_edits_remain_blocking_until_the_same_field_is_restored() {
    let source = "schema_version: 2\nflow:\n  name: Mixed\n  inputs: [{name: n, default: &shared 1}]\n  steps: [{id: fetch, kind: http, method: GET, url: https://example.test}]\n";
    let snapshot = Snapshot::parse(source).unwrap();
    let original = snapshot.flow().inputs.clone();
    let mut changed = original.clone();
    changed[0].default = Some(serde_json::json!(2));
    let mut library = FlowLibrary::default();
    let id = library.insert(snapshot);
    library.edit_inputs(id, &changed, false);
    assert!(library.get(id).unwrap().source_error().is_some());
    library.rename("Renamed".into());
    assert!(library.get(id).unwrap().source_error().is_some());
    assert!(library
        .get(id)
        .unwrap()
        .snapshot()
        .yaml()
        .unwrap()
        .contains("&shared 1"));
    library.edit_inputs(id, &original, false);
    assert!(library.get(id).unwrap().source_error().is_none());
}

#[test]
fn structural_edits_preserve_ids_references_and_opaque_definitions() {
    for source in [
        include_str!(
            "../../../../../crates/postman-flow/examples/flows/httpbingo_catalog.http.yml"
        ),
        include_str!("../../../../../crates/postman-flow/examples/flows/httpbingo_loops.http.yml"),
    ] {
        let document = parse_flow_yaml(source).unwrap();
        let mut library = FlowLibrary::default();
        let flow = library.insert(document.clone());
        let first = document.flow.steps[0].id.clone();
        assert!(library
            .reorder_step(flow, &first, StepDirection::Up)
            .is_none());
        assert_eq!(library.active().unwrap().revision(), 0);
        if document.flow.steps.len() > 1 {
            library
                .reorder_step(flow, &first, StepDirection::Down)
                .unwrap();
            let mut expected = document.clone();
            expected.flow.steps.swap(0, 1);
            assert_eq!(legacy(library.active().unwrap()), &expected);
            assert_eq!(library.active().unwrap().selected().unwrap().id, first);
            assert_eq!(
                parse_flow_yaml(&write_flow_yaml(&expected).unwrap()).unwrap(),
                expected
            );
            library
                .reorder_step(flow, &first, StepDirection::Up)
                .unwrap();
            assert_eq!(legacy(library.active().unwrap()), &document);
        }
        let before = library.active().unwrap().revision();
        let removed = library.remove_step(flow, &first).unwrap();
        let mut expected = document.clone();
        expected.flow.steps.remove(0);
        let surviving = step_ids(&expected.flow.steps);
        expected
            .editor
            .nodes
            .retain(|id, _| !removed.ids.contains(id) || surviving.contains(id));
        assert_eq!(legacy(library.active().unwrap()), &expected);
        assert_eq!(library.active().unwrap().revision(), before + 1);
        assert_eq!(
            parse_flow_yaml(&write_flow_yaml(&expected).unwrap()).unwrap(),
            expected
        );
        assert!(library.remove_step(flow, &first).is_none());
        library.edit_step(flow, &first, &StepEdit::Invalid);
        assert_eq!(library.active().unwrap().revision(), before + 1);
    }
}

#[test]
fn removal_selection_tombstones_and_flow_isolation() {
    let mut library = FlowLibrary::default();
    let first = library.create("First").unwrap();
    for _ in 0..3 {
        library.append_step();
    }
    library.select_step("request-2");
    library.remove_step(first, "request-2").unwrap();
    assert_eq!(
        library.active().unwrap().selected().unwrap().id,
        "request-3"
    );
    library.remove_step(first, "request-3").unwrap();
    assert_eq!(
        library.active().unwrap().selected().unwrap().id,
        "request-1"
    );
    let second = library.create("Second").unwrap();
    library.append_step();
    let other = library.active().unwrap().snapshot().clone();
    library.remove_step(first, "request-1").unwrap();
    assert_eq!(library.active().unwrap().id(), second);
    assert_eq!(library.active().unwrap().snapshot(), &other);
    library.select(first);
    assert!(library.active().unwrap().selected().is_none());
    library.append_step();
    assert_eq!(
        library.active().unwrap().selected().unwrap().id,
        "request-4"
    );
    assert!(library
        .reorder_step(first, "request-4", StepDirection::Down)
        .is_none());
    assert!(library
        .reorder_step(first, "request-4", StepDirection::Up)
        .is_none());
    assert!(library.remove_step(FlowId(999), "request-4").is_none());
}

#[test]
fn imported_nested_ids_are_reserved_after_removal() {
    let mut document = parse_flow_yaml(include_str!(
        "../../../../../crates/postman-flow/examples/flows/httpbingo_loops.http.yml"
    ))
    .unwrap();
    let loop_step = document
        .flow
        .steps
        .iter_mut()
        .find(|s| {
            matches!(
                s.request,
                HttpRequestSource::ForEach(_) | HttpRequestSource::RepeatUntil(_)
            )
        })
        .unwrap();
    match &mut loop_step.request {
        HttpRequestSource::ForEach(v) => v.steps[0].id = "request-1".into(),
        HttpRequestSource::RepeatUntil(v) => v.steps[0].id = "request-1".into(),
        _ => unreachable!(),
    }
    let ids: Vec<_> = document.flow.steps.iter().map(|s| s.id.clone()).collect();
    let mut library = FlowLibrary::default();
    let flow = library.insert(document);
    for id in ids {
        library.remove_step(flow, &id).unwrap();
    }
    library.append_step();
    assert_eq!(
        library.active().unwrap().selected().unwrap().id,
        "request-2"
    );
}

#[test]
fn structural_edits_leave_dependency_errors_for_the_compiler() {
    use postman_flow::ResponseExport;
    let mut library = FlowLibrary::default();
    let flow = library.create("References").unwrap();
    library.append_step();
    library.edit_step(
        flow,
        "request-1",
        &StepEdit::Url(TextTemplate::literal("https://httpbingo.org/uuid")),
    );
    library.edit_step(
        flow,
        "request-1",
        &StepEdit::Exports(vec![ResponseExport::json("uuid", "$.uuid")]),
    );
    library.append_step();
    library.edit_step(
        flow,
        "request-2",
        &StepEdit::Url(
            postman_flow::parse_text_expression(r#"{"output":{"step":"request-1","name":"uuid"}}"#)
                .unwrap(),
        ),
    );
    let valid = library.active().unwrap().snapshot().clone();
    assert_eq!(
        valid.compile(&Default::default()).unwrap().schema_version(),
        2
    );
    library
        .reorder_step(flow, "request-2", StepDirection::Up)
        .unwrap();
    let draft = library.active().unwrap().snapshot();
    assert!(draft.compile(&Default::default()).is_err());
    library
        .reorder_step(flow, "request-2", StepDirection::Down)
        .unwrap();
    library.remove_step(flow, "request-1").unwrap();
    let draft = library.active().unwrap().snapshot();
    assert_eq!(draft.flow().steps[0], valid.flow().steps[1]);
    assert!(draft.compile(&Default::default()).is_err());
}

#[test]
fn documents_keep_identity_selection_and_unfinished_edits() {
    let mut library = FlowLibrary::default();
    assert!(library.create("   ").is_err());
    assert!(library.create(&"流".repeat(81)).is_err());
    assert!(library.create("a\nb").is_err());
    assert!(library.drafts().is_empty());
    let first = library.create("第一个流程").unwrap();
    library.append_step();
    edit(&mut library, StepEdit::Name("请求用户".into()));
    edit(
        &mut library,
        StepEdit::Url(TextTemplate::literal("https://")),
    );
    edit(&mut library, StepEdit::Method(HttpMethod::POST));
    library.append_step();
    edit(&mut library, StepEdit::Name(String::new()));
    library.select_step("request-1");
    let original = library.active().unwrap().snapshot().clone();
    let revision = library.active().unwrap().revision();
    let second = library.create("第一个流程").unwrap();
    assert_ne!(first, second, "names do not identify documents");
    library.append_step();
    edit(
        &mut library,
        StepEdit::Url(TextTemplate::literal("https://httpbingo.org/get")),
    );
    library.select(first);
    assert_eq!(library.active().unwrap().snapshot(), &original);
    assert_eq!(
        library.active().unwrap().selected().unwrap().id,
        "request-1"
    );
    assert_eq!(library.active().unwrap().revision(), revision);
    library.rename(String::new());
    assert_eq!(library.active().unwrap().title(), "Untitled flow");
    assert_eq!(library.active().unwrap().id(), first);
    library.select_step("request-2");
    assert_eq!(library.active().unwrap().selected().unwrap().name, "");
    let revision = library.active().unwrap().revision();
    edit(&mut library, StepEdit::Name(String::new()));
    assert_eq!(library.active().unwrap().revision(), revision);
    assert!(!library.select(FlowId(999)));
    assert_eq!(library.active().unwrap().id(), first);
}

#[test]
fn basic_edits_preserve_catalog_expressions_conditions_options_and_layout() {
    let mut document = parse_flow_yaml(include_str!(
        "../../../../../crates/postman-flow/examples/flows/httpbingo_catalog.http.yml"
    ))
    .unwrap();
    document.flow.steps[1].when = Some(ConditionExpr::eq(
        JsonTemplate::input("client"),
        JsonTemplate::literal("postman-flow-yaml"),
    ));
    if let HttpRequestSource::Inline(request) = &mut document.flow.steps[1].request {
        request.options = RequestOptionOverrides {
            timeout_ms: Some(3456),
            ..Default::default()
        };
    }
    let original = document.clone();
    let mut library = FlowLibrary::default();
    library.insert(document);
    edit(&mut library, StepEdit::Method(HttpMethod::DELETE)); // API reference is not an inline request.
    edit(
        &mut library,
        StepEdit::Url(TextTemplate::literal("https://httpbingo.org/get")),
    );
    assert_eq!(legacy(library.active().unwrap()), &original);
    library.select_step("echo");
    assert_eq!(legacy(library.active().unwrap()), &original);
    edit(&mut library, StepEdit::Name("Updated echo".into()));
    edit(&mut library, StepEdit::Method(HttpMethod::PATCH));
    let mut expected = original;
    expected.flow.steps[1].name = "Updated echo".into();
    if let HttpRequestSource::Inline(request) = &mut expected.flow.steps[1].request {
        request.method = HttpMethod::PATCH;
    }
    assert_eq!(legacy(library.active().unwrap()), &expected);
    assert_eq!(
        parse_flow_yaml(&write_flow_yaml(&expected).unwrap()).unwrap(),
        expected
    );
    library.append_step();
    let draft = library.active().unwrap();
    assert_eq!(draft.flow().steps[..2], expected.flow.steps);
    let doc = legacy(draft);
    assert_eq!(doc.apis, expected.apis);
    assert_eq!(doc.editor, expected.editor);
    assert_eq!(draft.flow().inputs, expected.flow.inputs);
    assert_eq!(draft.flow().outputs, expected.flow.outputs);
}

fn edit(library: &mut FlowLibrary, edit: StepEdit) {
    let draft = library.active().unwrap();
    let flow = draft.id();
    let id = draft.selected().unwrap().id.clone();
    library.edit_step(flow, &id, &edit);
}

#[test]
fn request_field_edits_and_invalid_revisions_preserve_every_other_field() {
    let mut doc = parse_flow_yaml(include_str!(
        "../../../../../crates/postman-flow/examples/flows/httpbingo_catalog.http.yml"
    ))
    .unwrap();
    doc.flow.steps[1].when = Some(ConditionExpr::eq(
        JsonTemplate::input("client"),
        JsonTemplate::literal("test"),
    ));
    if let HttpRequestSource::Inline(r) = &mut doc.flow.steps[1].request {
        r.options.timeout_ms = Some(1379);
        r.auth = Some(postman_flow::AuthTemplate::HmacSha256 {
            secret: TextTemplate::parts([postman_flow::TemplatePart::Input("token".into())]),
            param: "sig".into(),
        });
    }
    let mut expected = doc.clone();
    let mut library = FlowLibrary::default();
    let id = library.insert(doc);
    let url = postman_flow::parse_text_expression(
        r#"{"coalesce":[{"input":"base_url"},{"calc":"inputs.fallback"}]}"#,
    )
    .unwrap();
    let headers = vec![(
        TextTemplate::literal("X-A"),
        TextTemplate::parts([postman_flow::TemplatePart::Input("token".into())]),
    )];
    let body = postman_flow::BodyTemplate::JsonValue(JsonTemplate::literal(serde_json::json!([
        true, 1, null
    ])));
    library.edit_step(id, "echo", &StepEdit::Url(url.clone()));
    library.edit_step(id, "echo", &StepEdit::Headers(headers.clone()));
    library.edit_step(id, "echo", &StepEdit::Body(body.clone()));
    if let HttpRequestSource::Inline(r) = &mut expected.flow.steps[1].request {
        r.url = url;
        r.headers = headers;
        r.body = body;
    }
    assert_eq!(legacy(library.active().unwrap()), &expected);
    let revision = library.active().unwrap().revision();
    library.edit_step(id, "echo", &StepEdit::Invalid);
    assert_eq!(library.active().unwrap().revision(), revision + 1);
    assert_eq!(legacy(library.active().unwrap()), &expected);
    library.edit_step(
        id,
        "seed",
        &StepEdit::Body(postman_flow::BodyTemplate::None),
    );
    assert_eq!(library.active().unwrap().revision(), revision + 1);
    let second = library.create("Other flow").unwrap();
    library.append_step();
    library.edit_step(id, "echo", &StepEdit::Name("Target identity".into()));
    assert_eq!(library.active().unwrap().id(), second);
    assert_eq!(
        library.active().unwrap().selected().unwrap().name,
        "Request 1"
    );
    library.select(id);
    expected.flow.steps[1].name = "Target identity".into();
    assert_eq!(legacy(library.active().unwrap()), &expected);
}

#[test]
fn definition_edits_preserve_requests_references_catalog_and_other_flows() {
    use postman_flow::{ResponseCheck, ResponseExport};
    let mut expected = parse_flow_yaml(include_str!(
        "../../../../../crates/postman-flow/examples/flows/httpbingo_catalog.http.yml"
    ))
    .unwrap();
    if let HttpRequestSource::Inline(r) = &mut expected.flow.steps[1].request {
        r.options.timeout_ms = Some(1379);
        r.auth = Some(postman_flow::AuthTemplate::HmacSha256 {
            secret: TextTemplate::literal("fixture"),
            param: "sig".into(),
        });
    }
    let mut library = FlowLibrary::default();
    let first = library.insert(expected.clone());
    let checks = vec![
        ResponseCheck::StatusEquals(201),
        ResponseCheck::JsonValueEquals {
            path: "$.json".into(),
            expected: JsonTemplate::literal(serde_json::json!({"key":[true,1,null]})),
        },
    ];
    let exports = vec![ResponseExport::json("renamed", "$.json.id").sensitive()];
    let condition = Some(ConditionExpr::eq(
        JsonTemplate::input("client"),
        JsonTemplate::literal("test"),
    ));
    for edit in [
        StepEdit::Checks(checks.clone()),
        StepEdit::Exports(exports.clone()),
        StepEdit::Condition(condition.clone()),
    ] {
        library.edit_step(first, "seed", &edit); // API is readonly, including delayed events.
    }
    assert_eq!(legacy(library.active().unwrap()), &expected);
    let second = library.create("Other flow").unwrap();
    library.append_step();
    let other = library.active().unwrap().snapshot().clone();
    for edit in [
        StepEdit::Checks(checks.clone()),
        StepEdit::Exports(exports.clone()),
        StepEdit::Condition(condition.clone()),
    ] {
        library.edit_step(first, "echo", &edit);
    }
    assert_eq!(library.active().unwrap().id(), second);
    assert_eq!(library.active().unwrap().snapshot(), &other);
    library.select(first);
    expected.flow.steps[1].checks = checks;
    expected.flow.steps[1].exports = exports;
    expected.flow.steps[1].when = condition;
    assert_eq!(legacy(library.active().unwrap()), &expected);
    assert_eq!(
        parse_flow_yaml(&write_flow_yaml(&expected).unwrap()).unwrap(),
        expected
    );
}

#[test]
fn transfer_is_atomic_and_preserves_destination_fields_and_reserved_ids() {
    let document = parse_flow_yaml(include_str!(
        "../../../../../crates/postman-flow/examples/flows/httpbingo_catalog.http.yml"
    ))
    .unwrap();
    let mut library = FlowLibrary::default();
    let target = library.insert(document.clone());
    let other = library.create("Other").unwrap();
    let request = HttpRequestTemplate::new(
        HttpMethod::GET,
        TextTemplate::literal("https://httpbingo.org/get"),
    );
    for destination in [
        TransferDestination::Existing(FlowId(999)),
        TransferDestination::New(" ".into()),
        TransferDestination::New("a\nb".into()),
    ] {
        assert!(library
            .append_request(&destination, Some("Copy".into()), request.clone())
            .is_err());
        assert_eq!(library.active().unwrap().id(), other);
        assert_eq!(library.drafts().len(), 2);
        assert_eq!(legacy(&library.drafts()[0]), &document);
        assert_eq!(library.drafts()[0].revision(), 0);
    }
    library
        .append_request(
            &TransferDestination::Existing(target),
            Some("Copy".into()),
            request.clone(),
        )
        .unwrap();
    let draft = library.active().unwrap();
    assert_eq!(draft.revision(), 1);
    let step = draft.selected().unwrap().clone();
    let mut expected = document;
    expected.flow.steps.push(step.clone());
    assert_eq!(legacy(draft), &expected);
    library.remove_step(target, &step.id).unwrap();
    library
        .append_request(
            &TransferDestination::Existing(target),
            Some("Next".into()),
            request,
        )
        .unwrap();
    assert_ne!(library.active().unwrap().selected().unwrap().id, step.id);
    assert_eq!(library.drafts()[1].revision(), 0);
}

#[test]
fn native_v2_reopens_empty_and_unfinished_drafts_with_structural_editing() {
    let mut library = FlowLibrary::default();
    let flow = library.create("Native").unwrap();
    let empty = library.get(flow).unwrap().snapshot();
    let yaml = empty.yaml().unwrap();
    assert!(yaml.starts_with("schema_version: 2\n"));
    assert!(yaml.contains("steps: []"));
    assert_eq!(&Snapshot::parse(&yaml).unwrap(), empty);
    library.append_step();
    edit(&mut library, StepEdit::Name("Unfinished".into()));
    library.append_step();
    library
        .reorder_step(flow, "request-2", StepDirection::Up)
        .unwrap();
    let draft = library.get(flow).unwrap().snapshot();
    let yaml = draft.yaml().unwrap();
    let tree: serde_json::Value = yaml_serde::from_str(&yaml).unwrap();
    let first = &tree["flow"]["steps"][0];
    assert_eq!(first["kind"], "http");
    assert_eq!(first["method"], "GET");
    assert_eq!(first["url"]["literal"], "");
    assert!(first.get("request").is_none());
    assert!(draft.compile(&Default::default()).is_err());

    let snapshot = Snapshot::parse(&yaml).unwrap();
    assert_eq!(&snapshot, draft);
    let reopened = library.insert(snapshot.clone());
    library.associate(
        reopened,
        "native.flow.yml".into(),
        yaml.into_bytes(),
        snapshot,
    );
    library
        .reorder_step(reopened, "request-2", StepDirection::Down)
        .unwrap();
    assert!(library.active().unwrap().is_dirty());
    library
        .reorder_step(reopened, "request-2", StepDirection::Up)
        .unwrap();
    assert!(!library.active().unwrap().is_dirty());
    library.remove_step(reopened, "request-2").unwrap();
    assert_eq!(
        library.active().unwrap().selected().unwrap().name,
        "Unfinished"
    );
    library.append_step();
    assert_eq!(library.active().unwrap().selected_id(), Some("request-3"));
    assert!(library.active().unwrap().is_dirty());
}

#[test]
fn unrelated_source_bytes_prevent_structural_edits_and_transfer() {
    let mut library = FlowLibrary::default();
    library.create("Native").unwrap();
    library.append_step();
    let yaml = library.active().unwrap().snapshot().yaml().unwrap();
    let source = format!("# retain this comment\n{yaml}");
    let flow = library.insert(Snapshot::parse(&source).unwrap());
    assert!(library.active().unwrap().selected().is_some());
    assert!(library
        .validate_destination(&TransferDestination::Existing(flow))
        .is_err());
    library.append_step();
    assert!(library.remove_step(flow, "request-1").is_none());
    assert_eq!(library.active().unwrap().revision(), 0);
    assert_eq!(library.active().unwrap().snapshot().yaml().unwrap(), source);
}
