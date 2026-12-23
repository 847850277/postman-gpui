use super::{fs, json, Command, Host, Value};
use tempfile::TempDir;

#[path = "analysis_hardening.rs"]
mod hardening;
#[path = "analysis_regressions.rs"]
mod regressions;

fn scope(host: &mut Host, doc: &Value, field: &str) -> Value {
    host.tool("resolve_scope", json!({"document":doc, "field":field}))
}

fn explain(host: &mut Host, doc: &Value) -> Value {
    host.tool("explain_flow", json!({"document":doc}))
}

fn both(host: &mut Host, doc: &Value) -> [Value; 2] {
    [scope(host, doc, "flow.outputs"), explain(host, doc)]
}

fn command(root: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"));
    cmd.arg("--root").arg(root.path());
    cmd
}

fn candidate<'a>(scope: &'a Value, name: &str) -> &'a Value {
    scope["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == name)
        .unwrap_or(&Value::Null)
}

fn edge<'a>(plan: &'a Value, name: &str, field: &str) -> &'a Value {
    plan["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["producer"]["name"] == name && d["consumer"]["field"] == field)
        .unwrap_or_else(|| panic!("missing {name} -> {field} in {plan}"))
}

#[test]
fn implicit_sql_contract_is_visible_only_after_its_producer() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let tools = host.call("tools/list", json!({}));
    for name in ["resolve_scope", "explain_flow"] {
        let tool = tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        assert!(tool["outputSchema"]["properties"]["diagnostics"].is_object());
    }
    let doc = host.tool("get_flow_example", json!({"id":"sql_scalar"}))["document"].take();
    let summary = host.tool("inspect_flow", json!({"document":doc}));
    assert_eq!(summary["steps"][0]["exports"], json!([]));
    let before = host.tool(
        "resolve_scope",
        json!({"document":doc,"field":"flow.steps[0]"}),
    );
    assert!(candidate(&before, "read.scalar").is_null());
    for field in ["flow.outputs", "flow.outputs[0].value", "flow.steps[1]"] {
        let after = host.tool("resolve_scope", json!({"document":doc,"field":field}));
        assert_eq!(after["valid"], true);
        for (name, shape) in [
            ("rows", "array"),
            ("first_row", "object|null"),
            ("scalar", "unknown"),
            ("row_count", "integer"),
            ("affected_rows", "integer"),
        ] {
            let c = candidate(&after, &format!("read.{name}"));
            assert_eq!(c["kind"], "sql_builtin");
            assert_eq!(c["value_type"], shape);
            assert_eq!(c["reference"], json!({"step":"read","output":name}));
            assert_eq!(c["origin"]["field"], "flow.steps[0]");
            assert_eq!(c["conditional"], false);
        }
    }
    let plan = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(
        edge(&plan, "read.scalar", "flow.outputs[0].value")["producer"]["kind"],
        "sql_builtin"
    );
    assert_eq!(plan["steps"][0]["possible_write"], false);
    assert!(!plan.to_string().contains("SELECT"));
    host.finish();
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn repair_then_focus_on_incoming_and_outgoing_sql_dependencies() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc =
        host.tool("get_flow_example", json!({"id":"api_db_verification"}))["document"].take();
    doc["flow"]["inputs"][1]["default"] = json!("private-default");
    doc["flow"]["inputs"][1]["sensitive"] = json!(true);
    doc["flow"]["steps"][1]["params"]["id"] = json!({"step":"register","output":"user_id"});
    let field = "flow.steps[1].params.id";
    let broken = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(broken["valid"], false);
    assert_eq!(broken["next_tool"], "resolve_scope");
    assert_eq!(broken["scope_fields"], json!([field]));
    assert_eq!(broken["steps"], json!([]));
    let scope = host.tool("resolve_scope", json!({"document":doc,"field":field}));
    assert_eq!(scope["valid"], false);
    assert_eq!(scope["diagnostics"], broken["diagnostics"]);
    assert_eq!(scope["diagnostics"][0]["code"], "UnavailableOutput");
    assert_eq!(scope["diagnostics"][0]["location"]["field"], field);
    assert_eq!(candidate(&scope, "register.token")["sensitive"], true);
    assert!(candidate(&scope, "persisted.name").is_null());
    let id = candidate(&scope, "register.id");
    doc["flow"]["steps"][1]["params"]["id"] = id["reference"].clone();
    assert_eq!(
        host.tool("validate_flow", json!({"document":doc}))["valid"],
        true
    );
    let plan = host.tool(
        "explain_flow",
        json!({"document":doc, "step_id":"persisted"}),
    );
    assert_eq!(plan["steps"].as_array().unwrap().len(), 1);
    assert_eq!(plan["steps"][0]["profile"], "accounts");
    assert_eq!(edge(&plan, "register.id", field)["producer"], *id);
    let use_site = edge(
        &plan,
        "persisted.name",
        "flow.steps[2].body.value.object.name",
    );
    assert_eq!(use_site["consumer"]["step_id"], "verify");
    assert_eq!(
        use_site["producer"]["origin"]["field"],
        "flow.steps[1].exports.name"
    );
    assert!(!plan.to_string().contains("register.token"));
    let overview = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(overview["steps"][0]["possible_write"], true);
    for result in [scope, plan, broken, overview] {
        for secret in [
            "private-default",
            "Authorization",
            "Bearer",
            "SELECT",
            "/accounts",
            "$.token",
        ] {
            assert!(!result.to_string().contains(secret), "{secret}");
        }
    }
    host.finish();
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

const LOOPS: &str = r#"
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: lexical
  inputs: [{name: item}, {name: enabled}]
  steps:
    - {id: seed, kind: iteration_outcome}
    - id: outer
      kind: for_each
      as: item
      items: {input: item}
      max_iterations: 3
      steps:
        - id: inner
          kind: for_each
          as: item
          index_as: pos
          items: {input: item}
          max_iterations: 2
          steps:
            - id: read
              kind: sql
              datasource: db
              dialect: sqlite
              sql: SELECT ?
              params: [{calc: item + pos}]
          exports: [{name: values, collect: {step: read, name: scalar}}]
      exports: [{name: nested, collect: {step: inner, name: values}}]
    - id: poll
      kind: repeat_until
      max_iterations: 3
      interval_ms: 2
      timeout_ms: 50
      carry: [{name: count, initial: {literal: 0}, from: {step: next, name: scalar}}]
      steps:
        - id: next
          kind: sql
          datasource: db
          dialect: sqlite
          sql: SELECT :n
          params: {n: {input: count}}
      until: {gt: [{step: next, output: scalar}, {input: count}]}
    - id: guarded
      kind: iteration_outcome
      when: {eq: [{input: enabled}, {literal: true}]}
  outputs:
    - {name: results, value: {step: outer, output: nested}}
    - {name: fallback, value: {coalesce: [{step: guarded, output: failure_count}, {literal: 0}]}}
"#;

#[test]
fn compiler_visibility_for_nested_collect_carry_shadowing_and_guards() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let plan = host.tool("explain_flow", json!({"yaml":LOOPS}));
    assert_eq!(plan["valid"], true, "{plan}");
    let mut scope = |field: &str| host.tool("resolve_scope", json!({"yaml":LOOPS,"field":field}));
    let inner = "flow.steps[1].steps[0]";
    let param = format!("{inner}.steps[0].params[0].calc");
    let at = scope(&param);
    assert_eq!(
        candidate(&at, "item")["origin"]["field"],
        format!("{inner}.as")
    );
    assert_eq!(
        edge(&plan, "item", &param)["producer"],
        *candidate(&at, "item")
    );
    assert_eq!(candidate(&at, "pos")["value_type"], "integer");
    assert_eq!(
        plan["steps"][3]["enclosing_loops"],
        json!(["outer", "inner"])
    );
    assert_eq!(
        candidate(&scope("flow.steps[1].steps[0].items"), "item")["origin"]["field"],
        "flow.steps[1].as"
    );
    let collect = scope("flow.steps[1].exports[0].collect");
    assert_eq!(collect["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(
        candidate(&collect, "inner.values")["reference"],
        json!({"step":"inner","name":"values"})
    );
    assert!(candidate(&scope("flow.steps[2].carry[0].initial"), "count").is_null());
    let from = scope("flow.steps[2].carry[0].from");
    assert!(candidate(&from, "seed.failure_count").is_null());
    assert_eq!(candidate(&from, "next.scalar")["kind"], "sql_builtin");
    assert_eq!(
        candidate(&scope("flow.steps[2].until"), "count")["kind"],
        "carry"
    );
    edge(&plan, "next.scalar", "flow.steps[2].carry[0].from");
    let end = scope("flow.outputs");
    for hidden in ["pos", "read.scalar", "inner.values", "next.scalar", "count"] {
        assert!(candidate(&end, hidden).is_null(), "{hidden}");
    }
    assert_eq!(candidate(&end, "item")["kind"], "input");
    assert_eq!(candidate(&end, "outer.nested")["value_type"], "array");
    assert_eq!(
        candidate(&end, "guarded.failure_count")["conditional"],
        true
    );
    assert_eq!(
        edge(
            &plan,
            "guarded.failure_count",
            "flow.outputs[1].value.coalesce[0]"
        )["conditional"],
        true
    );
    assert_eq!(plan["steps"][6]["guard"]["field"], "flow.steps[3].when");
    host.finish();
}

#[test]
fn api_and_collection_bindings_do_not_escape_or_change_the_items_scope() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = json!({
        "schema_version":2,
        "apis":{"send":{"parameters":["arg"],"request":{"method":"POST","url":"https://example.invalid","body":{"kind":"json","value":{"input":"arg"}}}}},
        "flow":{"name":"nested","inputs":[{"name":"records","sensitive":true},{"name":"row"}],"steps":[
            {"id":"seed","kind":"iteration_outcome"},
            {"id":"call","kind":"http","api":"send","bindings":{"arg":{"map":{
                "items":{"input":"records"},"as":"row","index_as":"n","max_items":2,
                "value":{"filter":{"items":{"input":"row"},"as":"row","max_items":2,"where":{"gt":[{"input":"row"},{"input":"n"}]}}}
            }}}}
        ]}
    });
    let base = "flow.steps[1].bindings.arg.map";
    let filter = format!("{base}.value.filter");
    let mut scope = |field: &str| host.tool("resolve_scope", json!({"document":doc,"field":field}));
    let api = scope("apis.send.request.body.value");
    assert_eq!(api["valid"], true, "{api}");
    assert_eq!(candidate(&api, "arg")["kind"], "api_parameter");
    assert_eq!(candidate(&api, "arg")["sensitive"], true);
    for hidden in ["row", "records", "seed.failure_count", "n"] {
        assert!(candidate(&api, hidden).is_null());
    }
    let caller = scope(&format!("{base}.items"));
    assert!(candidate(&caller, "arg").is_null());
    assert_eq!(candidate(&caller, "row")["kind"], "input");
    let items = scope(&format!("{filter}.items"));
    assert_eq!(
        candidate(&items, "row")["origin"]["field"],
        format!("{base}.as")
    );
    assert_eq!(candidate(&items, "row")["sensitive"], true);
    let predicate = format!("{filter}.where.gt[0]");
    let inside = scope(&predicate);
    assert_eq!(
        candidate(&inside, "row")["origin"]["field"],
        format!("{filter}.as")
    );
    assert_eq!(candidate(&inside, "n")["kind"], "collection_index");
    let after = scope("flow.outputs");
    assert_eq!(candidate(&after, "row")["kind"], "input");
    assert!(candidate(&after, "n").is_null());
    let plan = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(
        edge(&plan, "row", &predicate)["producer"],
        *candidate(&inside, "row")
    );
    edge(&plan, "arg", "apis.send.request.body.value");
    doc["apis"]["send"]["request"]["body"]["value"] = json!({"input":"records"});
    let invalid = host.tool(
        "resolve_scope",
        json!({"document":doc,"field":"apis.send.request.body.value"}),
    );
    assert_eq!(invalid["valid"], false);
    assert_eq!(invalid["diagnostics"][0]["code"], "UnknownInput");
    assert!(candidate(&invalid, "records").is_null());
    assert_eq!(candidate(&invalid, "arg")["kind"], "api_parameter");
    host.finish();
}

#[test]
fn prefixes_preserve_original_fields_and_distinguish_transaction_uses() {
    let root = tempfile::tempdir().unwrap();
    let entry = r#"
schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: twice
  steps:
    - {include: part.yml, prefix: a}
    - {include: part.yml, prefix: b}
"#;
    let part = r#"
flow:
  steps:
    - {id: begin, kind: sql_transaction, datasource: db, dialect: sqlite, transaction: tx, mode: write, action: begin}
    - {id: read, kind: sql, datasource: db, dialect: sqlite, transaction: tx, sql: SELECT 1}
    - {id: bind, kind: sql, datasource: db, dialect: sqlite, transaction: tx, sql: 'SELECT ?', params: [{step: read, output: scalar}]}
    - {id: finish, kind: sql_transaction, datasource: db, dialect: sqlite, transaction: tx, action: commit}
"#;
    let path = "entry.flow.yml";
    fs::write(root.path().join(path), entry).unwrap();
    fs::write(root.path().join("part.yml"), part).unwrap();
    let mut host = Host::start(&mut command(&root));
    let plan = host.tool("explain_flow", json!({"path":path}));
    assert_eq!(plan["valid"], true, "{plan}");
    assert_eq!(plan["steps"][0]["action"], "begin");
    assert_eq!(plan["steps"][3]["action"], "commit");
    assert_eq!(plan["steps"][3]["transaction"], "tx");
    assert_eq!(plan["steps"][0]["possible_write"], true);
    assert_eq!(plan["steps"][1]["profile"], "db");
    for (prefix, i) in [("a", 2), ("b", 6)] {
        let field = format!("flow.steps[{i}].params[0]");
        let name = format!("{prefix}_read.scalar");
        let scope = host.tool("resolve_scope", json!({"path":path,"field":field}));
        let dep = edge(&plan, &name, &field);
        assert_eq!(dep["producer"], *candidate(&scope, &name));
        assert_eq!(dep["consumer"], scope["position"]);
        assert_eq!(dep["consumer"]["step_id"], format!("{prefix}_bind"));
        assert_eq!(dep["consumer"]["file"], "part.yml");
        assert_eq!(dep["consumer"]["source_field"], "flow.steps[2].params[0]");
        assert_eq!(dep["producer"]["origin"]["source_field"], "flow.steps[1]");
    }
    host.finish();
    assert_eq!(fs::read_to_string(root.path().join(path)).unwrap(), entry);
    assert_eq!(
        fs::read_to_string(root.path().join("part.yml")).unwrap(),
        part
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
}

#[test]
fn legacy_syntax_draft_repair_and_bounded_focus() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = host.tool("get_flow_example", json!({"id":"api_catalog"}))["document"].take();
    let field = "flow.steps[1].request.url.concat[2]";
    doc["flow"]["steps"][1]["request"]["url"]["concat"][2]["output"]["name"] = json!("wrong");
    let scope = host.tool("resolve_scope", json!({"document":doc,"field":field}));
    assert_eq!(scope["valid"], false);
    let invalid = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(invalid["scope_fields"], json!([field]));
    let reference = &candidate(&scope, "seed.correlation_id")["reference"];
    assert_eq!(
        reference,
        &json!({"output":{"step":"seed","name":"correlation_id"}})
    );
    doc["flow"]["steps"][1]["request"]["url"]["concat"][2] = reference.clone();
    let plan = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(plan["valid"], true);
    edge(&plan, "seed.correlation_id", field);
    assert!(!plan.to_string().contains("this-is-data"));
    let steps: Vec<_> = (0..90)
        .map(|i| json!({"id":format!("s{i}"),"kind":"iteration_outcome"}))
        .collect();
    let large = json!({"schema_version":2,"flow":{"name":"bounded","steps":steps}});
    let overview = host.tool("explain_flow", json!({"document":large}));
    assert_eq!(overview["truncated"], true);
    assert!(overview["steps"].as_array().unwrap().len() <= 64);
    let focus = host.tool("explain_flow", json!({"document":large,"step_id":"s89"}));
    assert_eq!(focus["steps"][0]["id"], "s89");
    assert_eq!(focus["truncated"], false);
    for (name, args) in [
        (
            "resolve_scope",
            json!({"document":doc,"field":"flow.steps[99]"}),
        ),
        ("explain_flow", json!({"document":doc,"step_id":"missing"})),
        (
            "resolve_scope",
            json!({"document":doc,"yaml":"bad","field":"flow.outputs"}),
        ),
    ] {
        assert_eq!(
            host.call("tools/call", json!({"name":name,"arguments":args}))["isError"],
            true
        );
    }
    host.finish();
}

#[test]
fn authoring_stays_offline_even_on_an_execution_enabled_host() {
    let root = tempfile::tempdir().unwrap();
    let listener = super::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let policy = root.path().join("policy.yml");
    fs::write(
        &policy,
        format!(
            r#"
http_allowlist: [{{schemes: [http], host: 127.0.0.1, ports: [{port}]}}]
datasources: {{db: {{dialect: sqlite, path: unopened.sqlite}}}}
"#
        ),
    )
    .unwrap();
    let mut host = Host::start(
        command(&root)
            .args(["--enable-run", "--policy"])
            .arg(&policy),
    );
    let doc = json!({"schema_version":2, "datasources":{"db":{"dialect":"sqlite"}},
    "flow":{"name":"offline","steps":[
      {"kind":"http","id":"fetch","method":"POST","url":format!("http://127.0.0.1:{port}/private-url"),
       "headers":[{"name":"X-Private-Header","value":"hidden-value"}],
       "exports":[{"name":"secret","path":"$.private"}]},
      {"kind":"sql","id":"check","datasource":"db","dialect":"sqlite","sql":"SELECT :id as private_column",
       "params":{"id":{"step":"fetch","output":"secret"}}}
    ]}});
    let scope = host.tool(
        "resolve_scope",
        json!({"document":doc,"field":"flow.outputs"}),
    );
    let graph = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(candidate(&scope, "check.scalar")["sensitive"], true);
    for reply in [scope, graph] {
        assert_eq!(reply["valid"], true, "{reply}");
        for secret in [
            "hidden-value",
            "X-Private-Header",
            "private-url",
            "private_column",
            "unopened.sqlite",
            "SELECT",
        ] {
            assert!(!reply.to_string().contains(secret), "{secret}");
        }
    }
    host.finish();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        super::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn invalid_collect_and_carry_offer_only_their_own_body_outputs() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let yaml = LOOPS
        .replace(
            "step: inner, name: values",
            "step: seed, name: failure_count",
        )
        .replace(
            "step: next, name: scalar",
            "step: seed, name: failure_count",
        );
    let graph = host.tool("explain_flow", json!({"yaml":yaml}));
    let fields = [
        "flow.steps[1].exports[0].collect",
        "flow.steps[2].carry[0].from",
    ];
    assert_eq!(graph["valid"], false);
    assert_eq!(graph["scope_fields"], json!(fields));
    assert_eq!(graph["dependencies"], json!([]));
    for (field, name) in fields.into_iter().zip(["inner.values", "next.scalar"]) {
        let scope = host.tool("resolve_scope", json!({"yaml":yaml,"field":field}));
        assert!(!candidate(&scope, name).is_null());
        assert!(candidate(&scope, "seed.failure_count").is_null());
    }
    host.finish();
}

#[test]
fn dotted_calc_symbol_uses_the_exact_input_and_explicit_output_stays_available() {
    let root = tempfile::tempdir().unwrap();
    let mut host = Host::start(&mut command(&root));
    let mut doc = json!({
        "schema_version":2,
        "flow":{"name":"shadow","inputs":[{"name":"seed.failure_count"}],
            "steps":[{"id":"seed","kind":"iteration_outcome"}],
            "outputs":[
                {"name":"input","value":{"calc":"seed.failure_count + 1"}},
                {"name":"output","value":{"step":"seed","output":"failure_count"}}
            ]
        }
    });
    let field = "flow.outputs[0].value.calc";
    let scope = host.tool("resolve_scope", json!({"document":doc,"field":field}));
    let symbol = "seed.failure_count";
    let matches: Vec<_> = scope["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["name"] == symbol)
        .collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["kind"], "input");
    let plan = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(edge(&plan, symbol, field)["producer"], *matches[0]);
    assert_eq!(
        edge(&plan, symbol, "flow.outputs[1].value")["producer"]["kind"],
        "iteration_outcome"
    );
    doc["flow"]["outputs"][0]["value"]["calc"] = matches[0]["reference"].clone();
    let corrected = host.tool("explain_flow", json!({"document":doc}));
    assert_eq!(corrected["valid"], true);
    assert_eq!(edge(&corrected, symbol, field)["producer"]["kind"], "input");
    host.finish();
}
