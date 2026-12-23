use postman_flow::multi::{self, CompileOptions, DomainSet, FlowDiagnostic};
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn draft(step: Value) -> Value {
    json!({"schema_version":2,"flow":{"name":"authoring","steps":[step]}})
}
fn outcome() -> Value {
    json!({"kind":"iteration_outcome","id":"state"})
}
fn http() -> Value {
    json!({"kind":"http","id":"ping","method":"GET","url":"https://service.example/"})
}
fn sql() -> Value {
    json!({"kind":"sql","id":"q","dialect":"sqlite","datasource":"db","sql":"SELECT 1"})
}
fn validator(domains: DomainSet) -> jsonschema::Validator {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&multi::multi_flow_schema_json(domains))
        .unwrap()
}
fn assert_round_trip(source: &str, domains: DomainSet) {
    let doc = multi::parse_document(source).unwrap();
    let summary = doc.summary();
    let canonical = multi::write_document_yaml(&doc).unwrap();
    let parsed = multi::parse_document(&canonical).unwrap();
    assert_eq!(summary, parsed.summary());
    assert_eq!(canonical, multi::write_document_yaml(&parsed).unwrap());
    let options = CompileOptions {
        domains,
        ..Default::default()
    };
    let a = doc.compile(&options).unwrap();
    let b = parsed.compile(&options).unwrap();
    assert_eq!((a.name(), a.step_count()), (b.name(), b.step_count()));
    let wire: Value = yaml_serde::from_str(&canonical).unwrap();
    if summary.schema_version == 2 {
        let v = validator(domains);
        assert!(v.is_valid(&wire), "{:?}", v.iter_errors(&wire).next());
    }
    #[cfg(feature = "http")]
    if summary.schema_version == 1 {
        let schema = serde_json::from_str(postman_flow::FLOW_DOCUMENT_SCHEMA_JSON).unwrap();
        assert!(jsonschema::validator_for(&schema).unwrap().is_valid(&wire));
    }
}

fn refs<'a>(v: &'a Value, defs: &'a Value, seen: &mut BTreeSet<&'a str>) {
    match v {
        Value::Array(items) => items.iter().for_each(|v| refs(v, defs, seen)),
        Value::Object(map) => {
            if let Some(r) = map.get("$ref") {
                let id = r
                    .as_str()
                    .unwrap()
                    .strip_prefix("#/$defs/")
                    .expect("local definition");
                if seen.insert(id) {
                    refs(defs.get(id).expect("resolved definition"), defs, seen);
                }
            }
            for (k, v) in map {
                if k != "$defs" {
                    refs(v, defs, seen);
                }
            }
        }
        _ => (),
    }
}
#[test]
fn every_enabled_definition_is_reachable_and_every_reference_resolves() {
    for domains in [
        DomainSet::ALL,
        DomainSet::NONE,
        DomainSet::SQL,
        DomainSet::HTTP,
    ] {
        let schema = multi::multi_flow_schema_json(domains);
        let defs = &schema["$defs"];
        let mut seen = BTreeSet::new();
        refs(&schema, defs, &mut seen);
        assert_eq!(
            seen,
            defs.as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect()
        );
        let http = domains.http && cfg!(feature = "http");
        let sql = domains.sql && cfg!(feature = "sql");
        assert_eq!(seen.iter().any(|k| k.starts_with("http")), http);
        assert_eq!(seen.iter().any(|k| k.starts_with("sql")), sql);
        assert!(!seen.contains("text") && !seen.contains("json_expression"));
        let validate = validator(domains);
        assert_eq!(validate.is_valid(&draft(self::http())), http);
        assert_eq!(validate.is_valid(&draft(self::sql())), sql);
        assert_eq!(validate.is_valid(&draft(json!({"id":"t","kind":"sql_transaction","action":"rollback","dialect":"sqlite","datasource":"db","transaction":"tx"}))),sql);
        assert!(validate.is_valid(&draft(outcome())));
        for (key, enabled) in [("apis", http), ("datasources", sql)] {
            let mut doc = draft(outcome());
            doc[key] = json!({});
            assert_eq!(schema["properties"].get(key).is_some(), enabled);
            assert_eq!(validate.is_valid(&doc), enabled);
        }
    }
}

#[test]
fn kernel_schema_rejects_bad_steps_conditions_and_typed_payloads() {
    let v = validator(DomainSet::NONE);
    for step in [
        json!({"id":"loop","kind":"for_each","as":"item","items":{"literal":[]},"max_iterations":1,"steps":[]}),
        json!({"id":"loop","kind":"repeat_until","until":{"eq":["a","a"]},"interval_ms":1,"timeout_ms":10,"max_iterations":1,"steps":[]}),
        json!({"id":"s","kind":"other"}),
        json!({"id":"s","kind":"iteration_outcome","unknown":true}),
        json!({"id":"s","kind":"iteration_outcome","when":{"eq":["one"]}}),
    ] {
        assert!(!v.is_valid(&draft(step)));
    }
    let mut doc = draft(outcome());
    doc["flow"]["steps"] = json!([]);
    assert!(!v.is_valid(&doc));
    doc["flow"]["steps"] = json!([outcome()]);
    for expr in [
        json!({"calc":"  "}),
        json!({"coalesce":[]}),
        json!({"input":" "}),
        json!({"bad":"secret"}),
        json!({"literal":1,"other":1}),
    ] {
        doc["flow"]["outputs"] = json!([{"name":"value","value":expr}]);
        assert!(!v.is_valid(&doc));
    }
    for (kind, valid) in [
        (json!({"type":"null"}), true),
        (json!({"type":"bool","value":true}), true),
        (
            json!({"type":"int","value":"-170141183460469231731687303715884105728"}),
            true,
        ),
        (
            json!({"type":"decimal","value":{"coefficient":"-123400","scale":4}}),
            true,
        ),
        (
            json!({"type":"int","value":"170141183460469231731687303715884105728"}),
            false,
        ),
        (
            json!({"type":"int","value":"-170141183460469231731687303715884105729"}),
            false,
        ),
        (json!({"type":"bytes","value":[0,255]}), true),
        (
            json!({"type":"object","value":{"nested":{"sensitive":false,"value":{"type":"array","value":[]}}}}),
            true,
        ),
        (
            json!({"type":"timestamp","value":{"value":"2025-10-01T00:00:00Z","timezone":null}}),
            true,
        ),
        (json!({"type":"timestamp","value":"yesterday"}), false),
        (json!({"type":"bytes","value":[256]}), false),
        (json!({"type":"int","value":"12.5"}), false),
        (json!({"type":"int","value":1}), false),
        (
            json!({"type":"decimal","value":{"coefficient":"x","scale":1}}),
            false,
        ),
        (json!({"type":"array","value":["bad"]}), false),
        (json!({"type":"bool","value":"true"}), false),
        (json!({"type":"unknown"}), false),
        (json!({"type":"string","extra":"x","value":"s"}), false),
    ] {
        let typed = json!({"typed":{"sensitive":false,"value":kind}});
        doc["flow"]["outputs"] = json!([{"name":"value","value":typed}]);
        doc["flow"]["inputs"] = json!([{"name":"default_value","default":typed}]);
        assert_eq!(v.is_valid(&doc), valid, "{kind}");
        assert_eq!(
            multi::parse_document(&doc.to_string()).is_ok(),
            valid,
            "{kind}"
        );
        if valid {
            assert_round_trip(&doc.to_string(), DomainSet::NONE);
        }
    }
}

#[cfg(feature = "http")]
#[test]
fn v1_and_v2_http_catalog_hmac_and_bounded_loops_round_trip() {
    assert_round_trip(
        include_str!("../examples/flows/httpbingo_loops.http.yml"),
        DomainSet::HTTP,
    );
    let source = r#"
schema_version: 2
apis:
  signed:
    parameters: [key]
    request:
      method: POST
      url: 'https://service.example/'
      auth: {type: hmac_sha256, secret: {input: key}}
      body: {kind: url_encoded, value: 'a=1'}
      options: {redirect_policy: do_not_follow, timeout_ms: 7}
flow:
  name: signed requests
  inputs: [{name: key, sensitive: true}]
  steps:
    - {id: call, kind: http, api: signed, bindings: {key: {input: key}}, checks: [{kind: status, equals: 200}]}
    - id: poll
      kind: repeat_until
      until: {eq: [a, a]}
      interval_ms: 1
      timeout_ms: 100
      max_iterations: 1
      steps: [{id: check, kind: http, method: GET, url: 'https://service.example/'}]
"#;
    assert!(validator(DomainSet::HTTP).is_valid(&yaml_serde::from_str(source).unwrap()));
    assert_round_trip(source, DomainSet::HTTP);
    let summary = multi::parse_document(source).unwrap().summary();
    assert_eq!(summary.steps[0].request_kind, "api");
    assert_eq!(summary.steps[1].steps[0].request_kind, "http");
    for text in [
        include_str!("../examples/flows/httpbingo_minimal.http.yml"),
        source,
    ] {
        let d = multi::parse_document(text)
            .unwrap()
            .compile(&CompileOptions {
                max_steps: Some(1),
                ..Default::default()
            })
            .err()
            .unwrap();
        assert!(d
            .diagnostics()
            .iter()
            .any(|d| d.code == "StepLimitExceeded"));
    }
}

#[cfg(feature = "sql")]
#[test]
fn sql_query_bindings_projections_transactions_and_metadata_round_trip() {
    let source = r#"
schema_version: 2
datasources: {db: {dialect: sqlite, sensitive: true}}
flow:
  name: named and positional
  steps:
  - {id: begin, kind: sql_transaction, datasource: db, dialect: sqlite, transaction: tx, action: begin, isolation: serializable}
  - {id: read, kind: sql, datasource: db, dialect: sqlite, transaction: tx, sql: 'SELECT :n AS n', params: {n: {literal: 5}}, assertions: [{actual: {kind: row_count}, predicate: eq, expected: {literal: 1}}], exports: {n: {projection: {kind: cell, row: 0, column: n}}}}
  - {id: bind, kind: sql, datasource: db, dialect: sqlite, transaction: tx, sql: 'SELECT ?', params: [{step: read, output: n}]}
  - {id: commit, kind: sql_transaction, datasource: db, dialect: sqlite, transaction: tx, action: commit}
"#;
    let v = validator(DomainSet::SQL);
    let mut doc: Value = yaml_serde::from_str(source).unwrap();
    assert!(v.is_valid(&doc));
    assert_round_trip(source, DomainSet::SQL);
    for key in ["url", "url_env", "dsn", "path", "password", "username"] {
        doc["datasources"]["db"][key] = json!("private");
        assert!(!v.is_valid(&doc));
        doc["datasources"]["db"]
            .as_object_mut()
            .unwrap()
            .remove(key);
    }
    doc["flow"]["steps"][1]["exports"] = json!({" ":{ "projection":{"kind":"rows"}}});
    assert!(!v.is_valid(&doc));
    doc["flow"]["steps"][1]["exports"] = json!({});
    doc["flow"]["steps"][1]["datasource"] = json!("  ");
    assert!(!v.is_valid(&doc));
}

#[cfg(all(feature = "http", feature = "sql"))]
#[test]
fn all_reference_flows_round_trip_in_the_combined_schema() {
    for source in [
        include_str!("../examples/multi_domain/api_db_verification.flow.yaml"),
        include_str!("../examples/multi_domain/binance_price_monitor.flow.yaml"),
        include_str!("../examples/multi_domain/controlled_batch_renewal.flow.yaml"),
    ] {
        assert_round_trip(source, DomainSet::ALL);
    }
}

#[test]
fn canonical_yaml_respects_nesting_after_typed_default_expansion() {
    // The integer needs a lossless typed encoding. Each enclosing array
    // then occupies three levels in the saved document.
    let save = |levels| {
        let source = format!(
            r#"schema_version: 2
flow:
  name: nested
  inputs:
    - name: data
      default: {}9007199254740993{}
  steps: [{{id: state, kind: iteration_outcome}}]
"#,
            "[".repeat(levels),
            "]".repeat(levels)
        );
        multi::write_document_yaml(&multi::parse_document(&source).unwrap())
    };
    let yaml = save(29).unwrap();
    multi::parse_document(&yaml).expect("canonical YAML must remain readable");
    assert_eq!(save(30).unwrap_err().diagnostics()[0].code, "NestingLimit");
}

fn diagnostic(src: &str, domains: DomainSet) -> FlowDiagnostic {
    let problem = multi::parse_document(src)
        .and_then(|d| {
            d.compile(&CompileOptions {
                domains,
                ..Default::default()
            })
        })
        .err()
        .expect("expected diagnostic");
    let d = problem.diagnostics().remove(0);
    let wire = serde_json::to_string(&d).unwrap();
    assert!(!wire.contains("private-canary") && !problem.to_string().contains("private-canary"));
    assert!(!d.hint.is_empty() && !d.message.is_empty() && !d.location.field.is_empty());
    assert_eq!(d, serde_json::from_str(&wire).unwrap());
    d
}
#[test]
fn malformed_yaml_and_versions_have_safe_categorical_diagnostics() {
    for (src, code) in [
        ("schema_version: [", "Syntax"),
        ("schema_version: 99", "UnsupportedVersion"),
        ("schema_version: 2\nschema_version: 2", "DuplicateKey"),
        ("schema_version: 2\nx: !private private-canary", "YamlTag"),
        ("schema_version: 2\n1: private-canary", "NonStringKey"),
        ("schema_version: 2\nx: .nan", "NonFiniteNumber"),
    ] {
        let d = diagnostic(src, DomainSet::ALL);
        assert_eq!(d.code, code);
        if code == "Syntax" {
            assert!(d.location.line.is_some() && d.location.column.is_some());
        }
    }
    assert_eq!(
        diagnostic(&" ".repeat(2 * 1024 * 1024 + 1), DomainSet::ALL).code,
        "DocumentTooLarge"
    );
    assert_eq!(
        diagnostic(
            &format!("x: {}0{}", "[".repeat(100), "]".repeat(100)),
            DomainSet::ALL
        )
        .code,
        "NestingLimit"
    );
}

#[cfg(all(feature = "http", feature = "sql"))]
#[test]
fn parse_and_compile_errors_identify_the_failing_location_without_source_values() {
    for (step, code, field) in [
        (
            json!({"kind":"private-canary","id":"bad"}),
            "UnknownStepKind",
            "kind",
        ),
        (
            json!({"kind":"http","id":"bad","method":"private-canary","url":"u"}),
            "InvalidRequest",
            "method",
        ),
        (
            json!({"kind":"http","id":"bad","method":"GET","url":""}),
            "InvalidRequest",
            "url",
        ),
        (
            json!({"kind":"http","id":"bad","method":"GET","url":{"calc":"private-canary("}}),
            "InvalidExpression",
            "url",
        ),
        (
            json!({"kind":"http","id":"bad","api":"private-canary"}),
            "UnknownApi",
            "api",
        ),
        (
            json!({"kind":"http","id":"bad","method":"GET","url":"u","checks":[{"kind":"status","equals":5}]}),
            "InvalidStatus",
            "checks[0].equals",
        ),
        (
            json!({"kind":"http","id":"bad","method":"GET","url":"u","exports":[{"name":"x","path":"private-canary"}]}),
            "InvalidJsonPath",
            "exports[0].path",
        ),
        (
            json!({"kind":"sql","id":"bad","datasource":"db","dialect":"sqlite","sql":"SELECT 1","exports":{"x":{"projection":{"kind":"rows","extra":"private-canary"}}}}),
            "InvalidProjection",
            "exports.x.projection",
        ),
    ] {
        let d = diagnostic(&draft(step).to_string(), DomainSet::ALL);
        assert_eq!(d.code, code);
        assert_eq!(d.location.step_id.as_deref(), Some("bad"));
        assert_eq!(d.location.field, format!("flow.steps[0].{field}"));
    }
    assert_eq!(
        diagnostic(&draft(http()).to_string(), DomainSet::NONE).code,
        "DomainDisabled"
    );
    assert_eq!(
        diagnostic(&draft(sql()).to_string(), DomainSet::NONE).code,
        "DomainDisabled"
    );
    let mut doc = draft(sql());
    doc["datasources"] = json!({"db":{"dialect":"private-canary"}});
    let d = diagnostic(&doc.to_string(), DomainSet::ALL);
    assert_eq!(d.code, "InvalidDatasource");
    assert!(d.location.field.starts_with("datasources.db"));
    doc["datasources"] = json!({"db":{"dialect":"sqlite"}});
    doc["flow"]["steps"][0]["sql"] = json!("SELECT '{{private-canary}}'");
    let e = multi::parse_document(&doc.to_string())
        .unwrap()
        .compile(&Default::default())
        .err()
        .unwrap();
    let multi::FlowProblem::Compile(ref originals) = e else {
        panic!("expected SQL domain diagnostic")
    };
    let d = &e.diagnostics()[0];
    assert_eq!(d.code, "SqlInterpolation");
    assert_eq!(d.message, originals[0].message);
    assert_eq!(Some(&d.hint), originals[0].hint.as_ref());
    assert_eq!(d.location.field, originals[0].location.field);
    assert_eq!(d.location.step_id, originals[0].location.step_id);
}

#[cfg(feature = "http")]
#[test]
fn legacy_and_catalog_diagnostics_preserve_identity_and_withhold_literals() {
    let mut doc = draft(http());
    doc["apis"] = json!({"template":{"parameters":["local"],"request":{"method":"GET","url":{"input":"private-canary"}}}});
    let d = diagnostic(&doc.to_string(), DomainSet::ALL);
    assert_eq!(d.code, "UnknownInput");
    assert_eq!(d.location.api_id.as_deref(), Some("template"));
    assert_eq!(d.location.field, "apis.template.request.url");
    doc["apis"]["template"]["request"]["url"] = json!({"input":"local"});
    doc["flow"]["steps"][0] =
        json!({"id":"call","kind":"http","api":"template","bindings":{"stray":"private-canary"}});
    assert_eq!(
        diagnostic(&doc.to_string(), DomainSet::ALL).code,
        "HttpBindings"
    );
    for (body, auth, field) in [
        (
            json!({"kind":"json","value":"body"}),
            json!({"type":"hmac_sha256","secret":"private-canary"}),
            "body",
        ),
        (
            json!({"kind":"none"}),
            json!({"type":"hmac_sha256","secret":"private-canary","param":"bad param"}),
            "auth.param",
        ),
    ] {
        let mut s = http();
        s["body"] = body;
        s["auth"] = auth;
        let doc = draft(s);
        assert!(!validator(DomainSet::HTTP).is_valid(&doc));
        let d = diagnostic(&doc.to_string(), DomainSet::HTTP);
        assert_eq!(d.location.field, format!("flow.steps[0].{field}"));
    }
    let mut s = http();
    s["headers"] = json!([{"name":"bad name","value":"private-canary"}]);
    assert_eq!(
        diagnostic(&draft(s).to_string(), DomainSet::ALL).code,
        "InvalidHeader"
    );
    let mut s = http();
    s["exports"] = json!([{"name":"same","path":"$.x"},{"name":"same","path":"$.y"}]);
    assert_eq!(
        diagnostic(&draft(s).to_string(), DomainSet::ALL).code,
        "DuplicateName"
    );

    let mut v1 = json!({"schema_version":1,"flow":{"name":"v1","steps":[{"id":"load","request":{"kind":"http","method":"GET","url":{"input":"private-canary"}}}]}});
    let d = diagnostic(&v1.to_string(), DomainSet::ALL);
    assert_eq!(d.code, "UnknownInput");
    assert_eq!(d.location.step_id.as_deref(), Some("load"));
    v1["flow"]["steps"][0]["request"]["method"] = json!("mysql://private-canary@host");
    let e = multi::parse_document(&v1.to_string()).err().unwrap();
    assert!(matches!(e, multi::FlowProblem::LegacyDocument(_)));
    assert!(!format!("{e:?} {e}").contains("private-canary"));
}

#[cfg(feature = "sql")]
#[test]
fn sql_guardrails_retain_the_domain_code_field_message_and_hint() {
    for (code, text, patch) in [
        ("SqlReadOnly", "DELETE FROM t WHERE id=1", json!({})),
        (
            "SqlWhereRequired",
            "UPDATE t SET id=1",
            json!({"mode":"write"}),
        ),
        (
            "SqlTableDenied",
            "INSERT INTO other VALUES (1)",
            json!({"mode":"write"}),
        ),
        (
            "SqlWriteDenied",
            "INSERT INTO t VALUES (1)",
            json!({"mode":"write","write_policy":{}}),
        ),
        ("SqlParameters", "SELECT :missing", json!({})),
        ("SqlSyntax", "SELECT (", json!({})),
        ("SqlInterpolation", "SELECT '{{private-canary}}'", json!({})),
        ("SqlUnsafeSyntax", "SELECT custom_side_effect()", json!({})),
        ("SqlStatementCount", "SELECT 1; SELECT 2", json!({})),
        ("SqlDatasource", "SELECT 1", json!({"datasource":"absent"})),
        (
            "SqlExport",
            "SELECT 1",
            json!({"exports":{"rows":{"projection":{"kind":"rows"}}}}),
        ),
        ("SqlTransaction", "SELECT 1", json!({"transaction":" "})),
    ] {
        let mut q = sql();
        q["sql"] = json!(text);
        q.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let mut doc = draft(q);
        doc["datasources"] = json!({"db":{"dialect":"sqlite","write_policy":{"insert":true,"update":true,"table_allowlist":["t"]}}});
        let e = multi::parse_document(&doc.to_string())
            .unwrap()
            .compile(&Default::default())
            .err()
            .expect(code);
        let multi::FlowProblem::Compile(ref original) = e else {
            panic!("expected SQL compiler diagnostic")
        };
        let d = &e.diagnostics()[0];
        assert_eq!(d.code, code);
        assert_eq!(d.message, original[0].message);
        assert_eq!(Some(&d.hint), original[0].hint.as_ref());
        assert_eq!(d.location.field, original[0].location.field);
        assert_eq!(d.location.step_id, original[0].location.step_id);
    }
}

#[test]
fn input_condition_and_kernel_errors_have_repair_hints() {
    let mut doc = draft(outcome());
    doc["flow"]["inputs"] = json!([{"name":"x","default":{"typed":{"value":"private-canary"}}}]);
    let d = diagnostic(&doc.to_string(), DomainSet::NONE);
    assert_eq!(d.code, "InvalidInputValue");
    assert_eq!(d.location.field, "flow.inputs[0].default");
    doc["flow"]["inputs"] = json!([]);
    doc["flow"]["steps"][0]["when"] = json!({"eq":["private-canary"]});
    assert_eq!(
        diagnostic(&doc.to_string(), DomainSet::NONE).code,
        "InvalidCondition"
    );
    doc["flow"]["steps"] = json!([outcome(), outcome()]);
    assert_eq!(
        diagnostic(&doc.to_string(), DomainSet::NONE).code,
        "DuplicateName"
    );
    doc["flow"]["steps"] = json!([]);
    assert_eq!(
        diagnostic(&doc.to_string(), DomainSet::NONE).code,
        "EmptyFlow"
    );
    doc["flow"]["steps"] = json!([{"kind":"for_each","id":"loop","as":"x","items":{"literal":[]},"max_iterations":0,"steps":[outcome()]}]);
    assert_eq!(
        diagnostic(&doc.to_string(), DomainSet::NONE).code,
        "InvalidLoop"
    );
    use postman_flow::kernel::{Diagnostic, DiagnosticCode, DiagnosticLocation};
    for code in [
        DiagnosticCode::InvalidName,
        DiagnosticCode::DuplicateName,
        DiagnosticCode::EmptyFlow,
        DiagnosticCode::StepLimitExceeded,
        DiagnosticCode::UnknownInput,
        DiagnosticCode::UnavailableOutput,
        DiagnosticCode::InvalidExpression,
        DiagnosticCode::ExpressionTooDeep,
        DiagnosticCode::InvalidLoop,
    ] {
        let e = multi::FlowProblem::Compile(vec![Diagnostic {
            code,
            location: DiagnosticLocation::root("flow"),
            message: "private-canary".into(),
            hint: None,
        }]);
        assert!(!e.diagnostics()[0].hint.is_empty());
        assert!(!e.to_string().contains("private-canary"));
    }
}

#[cfg(feature = "http")]
#[test]
fn invalid_unused_api_keeps_only_current_compiler_facts() {
    let mut info = postman_flow::kernel::authoring::AuthoringInfo {
        position: Some("flow.steps[1]".into()),
        ..Default::default()
    };
    let mut doc = draft(outcome());
    doc["flow"]["inputs"] = json!([{"name":"unrelated"}]);
    doc["apis"] = json!({"unused":{"request":{"method":"GET","url":{"input":"missing"}}}});
    let parse = |d: &Value| multi::parse_document(&d.to_string()).unwrap();
    let options = CompileOptions::default();
    let baseline = parse(&doc).compile(&options).err().unwrap().diagnostics();
    let error = parse(&doc)
        .compile_with_info(&options, Some(&mut info))
        .err()
        .unwrap();
    assert_eq!(error.diagnostics(), baseline);
    assert_eq!(baseline[0].code, "UnknownInput");
    assert_eq!(info.inputs, [("unrelated".into(), false)]);
    assert!(info.steps["state"].writes.contains_key("failure_count"));
    let visible = info.visible.as_ref().unwrap();
    assert!(visible.inputs.contains("unrelated"));
    assert!(visible
        .outputs
        .contains(&("state".into(), "failure_count".into())));
    parse(&draft(http()))
        .compile_with_info(&options, Some(&mut info))
        .unwrap();
    assert!(info.inputs.is_empty());
    assert!(!info.steps.contains_key("state"));
    assert!(info.visible.as_ref().unwrap().outputs.is_empty());
}
