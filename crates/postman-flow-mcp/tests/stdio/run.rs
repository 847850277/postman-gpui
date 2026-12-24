use super::*;
use std::path::Path;

fn host(root: &Path, policy: Value) -> Host {
    let config = root.join("host.yml");
    fs::write(&config, policy.to_string()).unwrap();
    Host::start(
        Command::new(env!("CARGO_BIN_EXE_postman-flow-mcp"))
            .env("RUST_LOG", "warn,postman_flow::runtime=debug")
            .stderr(fs::File::create(root.join("run.log")).unwrap())
            .arg("--root")
            .arg(root)
            .args(["--enable-run", "--policy"])
            .arg(config),
    )
}

fn run(host: &mut Host, args: Value) -> Value {
    let mut reply = host.call("tools/call", json!({"name":"run_flow","arguments":args}));
    // Check both the text representation and structuredContent.
    assert!(!reply.to_string().contains("CANARY"));
    assert_eq!(reply["isError"], false, "{reply}");
    reply["structuredContent"].take()
}

#[test]
fn masked_output_names_preserve_all_values_and_reserve_real_keys() {
    let root = tempfile::tempdir().unwrap();
    let mut server = host(root.path(), json!({}));
    let doc = json!({"schema_version":2,"flow":{
        "name":"regions","inputs":[{"name":"private","sensitive":true,"default":"CANARY"}],
        "steps":[{"id":"state","kind":"iteration_outcome"}],
        "outputs":[
            {"name":"region://east","value":{"literal":1}},
            {"name":"region://west","value":{"literal":2}},
            {"name":"region://north","value":{"input":"private"}},
            {"name":"[REDACTED]","value":{"literal":3}},
            {"name":"[REDACTED 2]","value":{"literal":4}}
        ]
    }});
    let result = run(&mut server, json!({"document":doc}));
    assert_eq!(result["outcome"], "succeeded", "{result}");
    assert_eq!(
        result["outputs"],
        json!({
            "[REDACTED]":3,"[REDACTED 2]":4,"[REDACTED 3]":1,
            "[REDACTED 4]":"[REDACTED]","[REDACTED 5]":2
        })
    );
    assert_eq!(result["redacted_outputs"], json!(["[REDACTED 4]"]));
    server.finish();
}

fn failing_query() -> Value {
    json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},
    "flow":{"name":"verify","steps":[{
        "id":"read","kind":"sql","datasource":"db","dialect":"sqlite","sql":"SELECT 1",
        "assertions":[{"actual":{"kind":"scalar"},"predicate":"eq","expected":{"literal":2}}]
    }]}})
}

#[test]
fn redacted_error_codes_preserve_failure_category_and_field() {
    let root = tempfile::tempdir().unwrap();
    let mut server = host(
        root.path(),
        json!({"datasources":{"db":{"dialect":"sqlite","path":"test.sqlite"}}}),
    );
    let mut doc = failing_query();
    doc["flow"]["inputs"] = json!([{"name":"hidden","sensitive":true}]);
    let result = run(
        &mut server,
        json!({"document":doc,"inputs":{"hidden":"Assertion"}}),
    );
    let d = &result["diagnostics"][0];
    assert_eq!(d["code"], "Sql[REDACTED]");
    assert_eq!(d["category"], "assertion_mismatch");
    assert_eq!(d["assertion_index"], 0);
    doc["flow"]["steps"][0]["assertions"][0]["expected"] = json!({"calc":"1 / 0"});
    let result = run(
        &mut server,
        json!({"document":doc,"inputs":{"hidden":"Unavailable"}}),
    );
    let d = &result["diagnostics"][0];
    assert_eq!(d["code"], "[REDACTED]Input");
    assert_eq!(d["category"], "execution");
    assert_eq!(
        d["location"]["field"],
        "flow.steps[0].assertions[0].expected"
    );
    doc["flow"]["steps"] = json!([{
        "id":"batch","kind":"for_each","items":{"input":"hidden"},"as":"row","max_iterations":1,
        "steps":[{"id":"state","kind":"iteration_outcome"}]
    }]);
    let result = run(
        &mut server,
        json!({"document":doc,"inputs":{"hidden":"Items"}}),
    );
    let d = &result["diagnostics"][0];
    assert_eq!(d["code"], "Invalid[REDACTED]");
    assert_eq!(d["location"]["field"], "flow.steps[0].items");
    server.finish();
}

#[test]
fn inline_failure_after_include_uses_original_index_for_drafts_and_files() {
    let root = tempfile::tempdir().unwrap();
    let mut server = host(
        root.path(),
        json!({"datasources":{"db":{"dialect":"sqlite","path":"test.sqlite"}}}),
    );
    fs::write(
        root.path().join("steps.yml"),
        json!({"flow":{"steps":[
            {"id":"first","kind":"iteration_outcome"},{"id":"second","kind":"iteration_outcome"}
        ]}})
        .to_string(),
    )
    .unwrap();
    let mut doc = failing_query();
    doc["flow"]["steps"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"include":"steps.yml"}));
    fs::write(root.path().join("entry.flow.yml"), doc.to_string()).unwrap();
    for args in [
        json!({"document":doc}),
        json!({"yaml":doc.to_string()}),
        json!({"path":"entry.flow.yml"}),
    ] {
        let result = run(&mut server, args.clone());
        let mut expected = json!({"field":"flow.steps[1].assertions[0]","step_id":"read"});
        if let Some(path) = args.get("path") {
            expected["file"] = path.clone();
        }
        assert_eq!(result["diagnostics"][0]["location"], expected, "{result}");
    }
    server.finish();
}

#[test]
fn continued_failure_uses_cli_iteration_numbers_and_original_fragment_fields() {
    let root = tempfile::tempdir().unwrap();
    let mut server = host(
        root.path(),
        json!({"datasources":{"db":{"dialect":"sqlite","path":"CANARY.sqlite"}}}),
    );
    let batch = json!({
        "id":"batch","kind":"for_each","items":{"literal":[1,2,3]},"as":"item",
        "max_iterations":3,"on_error":"continue","steps":[{
            "id":"test","kind":"sql","datasource":"db","dialect":"sqlite",
            "sql":"SELECT :n","params":{"n":{"input":"item"}},
            "assertions":[{"actual":{"kind":"scalar"},"predicate":"ne","expected":{"literal":2}}]
        }]
    });
    let mut doc = json!({"schema_version":2,"datasources":{"db":{"dialect":"sqlite"}},
        "flow":{"name":"batch test","steps":[batch]}});
    let result = run(&mut server, json!({"document":doc}));
    assert_eq!(result["outcome"], "completed_with_errors", "{result}");
    assert_eq!(result["diagnostics"].as_array().unwrap().len(), 1);
    let failure = &result["diagnostics"][0];
    assert_eq!(
        failure["location"]["field"],
        "flow.steps[0].steps[0].assertions[0]"
    );
    assert_eq!(
        failure["loop_path"],
        json!([{"step_id":"batch","iteration":2,"limit":3}])
    );
    for (i, outcome) in ["succeeded", "failed", "succeeded"].iter().enumerate() {
        let step = &result["steps"][i];
        assert_eq!(step["id"], "test");
        assert_eq!(step["outcome"], *outcome);
        assert_eq!(step["loop_path"][0]["iteration"], i + 1);
    }
    assert_eq!(result["steps"][3]["loop_path"], json!([]));

    let outer = json!({"kind":"for_each","id":"outer","items":{"literal":[0,1]},
        "max_iterations":2,"as":"group","on_error":"continue","steps":[batch]});
    fs::write(
        root.path().join("fragment.yml"),
        json!({"flow":{"steps":[outer]}}).to_string(),
    )
    .unwrap();
    doc["flow"]["steps"] =
        json!([{"id":"start","kind":"iteration_outcome"},{"include":"fragment.yml","prefix":"p"}]);
    fs::write(root.path().join("batch.flow.yml"), doc.to_string()).unwrap();
    let nested = run(&mut server, json!({"path":"batch.flow.yml"}));
    assert_eq!(nested["outcome"], "completed_with_errors", "{nested}");
    assert_eq!(nested["diagnostics"].as_array().unwrap().len(), 2);
    for i in 0..2 {
        let d = &nested["diagnostics"][i];
        assert_eq!(
            d["location"],
            json!({"file":"fragment.yml","field":"flow.steps[0].steps[0].steps[0].assertions[0]","step_id":"p_test"})
        );
        assert_eq!(
            d["loop_path"],
            json!([
                {"step_id":"p_outer","iteration":i+1,"limit":2},
                {"step_id":"p_batch","iteration":2,"limit":3}
            ])
        );
        assert_eq!(nested["steps"][2 + 4 * i]["loop_path"], d["loop_path"]);
    }
    server.finish();
}

#[test]
fn propagated_loop_failures_never_replay_errors_from_prior_iterations() {
    let root = tempfile::tempdir().unwrap();
    let mut server = host(root.path(), json!({}));
    // The first inner invocation has invalid items. On the second, only its
    // child fails. A search by step ID alone can replay the old InvalidItems.
    let doc = json!({"schema_version":2,"flow":{"name":"repeated loop","steps":[
        {"kind":"for_each","id":"outer","items":{"literal":[null,[1]]},"as":"row",
         "max_iterations":2,"on_error":"continue","steps":[
            {"kind":"for_each","id":"inner","items":{"input":"row"},"as":"item",
             "max_iterations":1,"steps":[
                {"kind":"http","id":"denied","method":"GET","url":"https://denied.invalid/"}
            ]}
        ]}
    ]}});
    let result = run(&mut server, json!({"document":doc}));
    let errors = result["diagnostics"].as_array().unwrap();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0]["code"], "InvalidItems");
    assert_eq!(
        errors[0]["location"]["field"],
        "flow.steps[0].steps[0].items"
    );
    assert_eq!(errors[0]["loop_path"][0]["iteration"], 1);
    assert_eq!(errors[1]["category"], "policy_denied");
    assert_eq!(errors[1]["loop_path"][0]["iteration"], 2);
    assert_eq!(errors[1]["loop_path"][1]["iteration"], 1);
    server.finish();
}

#[test]
fn missing_input_and_denied_target_do_not_echo_sensitive_labels_or_values() {
    let root = tempfile::tempdir().unwrap();
    let mut server = host(root.path(), json!({}));
    for version in [1, 2] {
        let step = if version == 1 {
            json!({"id":"CANARY","request":{"kind":"http","method":"GET","url":{"input":"host"}}})
        } else {
            json!({"id":"CANARY","kind":"http","method":"GET","url":{"input":"host"}})
        };
        let doc = json!({"schema_version":version,"flow":{"name":"CANARY","inputs":[
            {"name":"host"},{"name":"private","sensitive":true,"default":"CANARY"}],
            "steps":[{"id":"outer_CANARY","kind":"for_each","items":{"literal":[1]},"as":"item","max_iterations":1,"steps":[step]}]}});
        let missing = run(&mut server, json!({"document":doc}));
        assert_eq!(missing["steps"], json!([]));
        let diagnostic = &missing["diagnostics"][0];
        assert_eq!(diagnostic["category"], "missing_input");
        assert_eq!(diagnostic["location"]["field"], "flow.inputs[0]");
        assert_eq!(diagnostic["input_name"], "host");
        let denied = run(
            &mut server,
            json!({"document":doc,"inputs":{"host":"https://denied.invalid/CANARY"}}),
        );
        let diagnostic = &denied["diagnostics"][0];
        assert_eq!(diagnostic["category"], "policy_denied", "{denied}");
        assert_eq!(diagnostic["location"]["step_id"], "[REDACTED]");
        assert_eq!(diagnostic["loop_path"][0]["step_id"], "[REDACTED]");
        assert_eq!(denied["steps"][0]["loop_path"], diagnostic["loop_path"]);
        assert_eq!(denied["steps"][0]["kind"], "http");
        assert!(denied["steps"][0].get("status").is_none());
    }
    server.finish();
    assert!(!fs::read_to_string(root.path().join("run.log"))
        .unwrap()
        .contains("CANARY"));
}

#[test]
fn legacy_loop_deadline_during_a_wait_is_a_timeout_without_an_exchange() {
    let root = tempfile::tempdir().unwrap();
    let mut server = host(root.path(), json!({}));
    let doc = json!({"schema_version":1,"flow":{"name":"wait","steps":[
        {"id":"poll","kind":"repeat_until","max_iterations":3,"interval_ms":100,"timeout_ms":20,
         "until":{"eq":[{"literal":1},{"literal":2}]},
         "steps":[{"id":"skip","when":{"eq":[{"literal":1},{"literal":2}]},
            "request":{"kind":"http","method":"GET","url":{"literal":"https://denied.invalid/"}}}]}
    ]}});
    let result = run(&mut server, json!({"document":doc}));
    assert_eq!(result["outcome"], "failed", "{result}");
    let failure = &result["diagnostics"][0];
    assert_eq!(failure["category"], "timeout");
    assert_eq!(failure["step_kind"], "repeat_until");
    assert_eq!(failure["location"]["step_id"], "poll");
    assert_eq!(failure["loop_path"], json!([]));
    server.finish();
}

#[cfg(feature = "http-client")]
mod http {
    use super::*;
    use std::{io::Read, thread, time::Duration};

    fn policy(listener: &TcpListener) -> Value {
        json!({"http_allowlist":[{"schemes":["http"],"host":"127.0.0.1","ports":[listener.local_addr().unwrap().port()]}]})
    }

    fn responses(
        listener: TcpListener,
        replies: Vec<(u16, &'static str)>,
    ) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = BufReader::new(&stream);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(request.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        size = n.trim().parse().unwrap();
                    }
                }
                request.read_exact(&mut vec![0; size]).unwrap();
                write!(stream,"HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        })
    }

    #[test]
    fn account_state_failure_then_corrected_registration_masks_token() {
        let root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = policy(&listener);
        config["datasources"] = json!({"accounts":{"dialect":"sqlite","path":"accounts.sqlite"}});
        let db = rusqlite::Connection::open(root.path().join("accounts.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE accounts(id INTEGER, name TEXT, state TEXT);
            INSERT INTO accounts VALUES(7,'Ada','CANARY_pending')",
        )
        .unwrap();
        let mut server = host(root.path(), config);
        let yaml = include_str!(
            "../../../postman-flow/examples/multi_domain/api_db_verification.flow.yaml"
        );
        let missing = run(&mut server, json!({"yaml":yaml}));
        assert_eq!(missing["diagnostics"][0]["input_name"], "host");
        let args = json!({"yaml":yaml,"inputs":{"host":format!("http://{}",listener.local_addr().unwrap())}});
        let registered = (201, r#"{"id":7,"token":"CANARY_token"}"#);
        let worker = responses(
            listener,
            vec![registered, registered, (200, r#"{"verified":true}"#)],
        );
        let failed = run(&mut server, args.clone());
        assert_eq!(failed["outcome"], "failed", "{failed}");
        assert_eq!(failed["steps"][0]["status"], 201);
        assert!(failed["steps"][0]["elapsed_ms"].is_u64());
        assert_eq!(failed["diagnostics"].as_array().unwrap().len(), 1);
        let d = &failed["diagnostics"][0];
        assert_eq!(d["code"], "SqlAssertion");
        assert_eq!(d["category"], "assertion_mismatch");
        assert_eq!(d["step_kind"], "sql");
        assert_eq!(d["assertion_index"], 2);
        assert_eq!(
            d["location"],
            json!({"field":"flow.steps[1].assertions[2]","step_id":"persisted"})
        );
        db.execute("UPDATE accounts SET state='active'", [])
            .unwrap();
        let fixed = run(&mut server, args);
        assert_eq!(fixed["outcome"], "succeeded", "{fixed}");
        assert_eq!(fixed["diagnostics"], json!([]));
        assert_eq!(fixed["outputs"]["state"], "active");
        assert_eq!(fixed["outputs"]["token"], "[REDACTED]");
        assert_eq!(fixed["redacted_outputs"], json!(["token"]));
        worker.join().unwrap();
        server.finish();
    }

    #[test]
    fn v1_and_v2_report_each_failed_check_without_response_content() {
        let root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let mut server = host(root.path(), policy(&listener));
        let worker = responses(
            listener,
            vec![(200, r#"{"value":false,"token":"CANARY"}"#); 2],
        );
        for version in [1, 2] {
            let mut step = if version == 1 {
                json!({"id":"CANARY","request":{"kind":"http","method":"GET","url":{"literal":url}}})
            } else {
                json!({"id":"CANARY","kind":"http","method":"GET","url":url})
            };
            step["checks"] = json!([{"kind":"status","equals":200},
                {"kind":"jsonpath","path":"$.value","equals":{"literal":true}},
                {"kind":"jsonpath","path":"$.token","equals":{"literal":"CANARY_expected"}}]);
            let result = run(
                &mut server,
                json!({"document":{"schema_version":version,"flow":{"name":"verify","steps":[step]}}}),
            );
            assert_eq!(result["steps"][0]["status"], 200);
            assert_eq!(result["steps"][0]["id"], "[REDACTED]");
            assert_eq!(result["diagnostics"].as_array().unwrap().len(), 2);
            for i in 1..=2 {
                let d = &result["diagnostics"][i - 1];
                assert_eq!(d["category"], "assertion_mismatch");
                assert_eq!(d["check_index"], i);
                assert_eq!(d["location"]["field"], format!("flow.steps[0].checks[{i}]"));
                assert_eq!(d["location"]["step_id"], "[REDACTED]");
            }
        }
        worker.join().unwrap();
        server.finish();
    }

    #[test]
    fn request_and_run_timeouts_are_distinct_from_transport_errors() {
        let root = tempfile::tempdir().unwrap();
        // Leave the listener open without replying, then close it to refuse the final request.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/CANARY", listener.local_addr().unwrap());
        let args = json!({"document":{"schema_version":2,"flow":{"name":"slow","steps":[
            {"id":"fetch","kind":"http","method":"GET","url":url}]}}});
        let mut config = policy(&listener);
        for (request_ms, run_ms, outcome) in [(150, 5000, "failed"), (5000, 250, "timed_out")] {
            config["budgets"] =
                json!({"max_request_timeout_ms":request_ms,"run_timeout_ms":run_ms});
            let mut server = host(root.path(), config.clone());
            let result = run(&mut server, args.clone());
            assert_eq!(result["outcome"], outcome, "{result}");
            let d = &result["diagnostics"][0];
            assert_eq!(d["category"], "timeout");
            assert_eq!(d["location"]["step_id"], "fetch");
            assert_eq!(d["location"]["field"], "flow.steps[0]");
            server.finish();
        }
        drop(listener);
        config["budgets"] = json!({"run_timeout_ms":5000});
        let mut server = host(root.path(), config);
        let result = run(&mut server, args);
        assert_eq!(
            result["diagnostics"][0]["category"], "transport",
            "{result}"
        );
        server.finish();
    }
}
