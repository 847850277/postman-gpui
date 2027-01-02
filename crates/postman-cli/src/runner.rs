use std::collections::BTreeMap;

use crate::{flow_runner::run_flow_plan, HttpFile, RunReport};
use postman_flow::{
    kernel::{FlowInputs, FlowValue},
    multi::CompiledFlow,
};
use postman_http::{request::RequestOptions, HttpTransport};

pub fn compile_http_file(file: &HttpFile) -> Result<CompiledFlow, String> {
    compile_with_overrides(file, &BTreeMap::new())
}

fn compile_with_overrides(
    file: &HttpFile,
    overrides: &BTreeMap<String, String>,
) -> Result<CompiledFlow, String> {
    file.document_with_overrides(overrides)
        .map_err(|e| e.to_string())?
        .compile(&Default::default())
        .map_err(|e| e.to_string())
}

pub struct HeadlessRunner<T> {
    transport: T,
    options: RequestOptions,
}

impl<T> HeadlessRunner<T>
where
    T: HttpTransport + Clone,
{
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            options: RequestOptions::default(),
        }
    }

    pub fn with_options(mut self, options: RequestOptions) -> Self {
        self.options = options;
        self
    }

    pub async fn run(
        &self,
        file: &HttpFile,
        overrides: &BTreeMap<String, String>,
    ) -> Result<RunReport, String> {
        let (plan, inputs) = prepare_http_file(file, overrides)?;
        run_flow_plan(self.transport.clone(), plan, inputs, self.options).await
    }
}

pub fn prepare_http_file(
    file: &HttpFile,
    overrides: &BTreeMap<String, String>,
) -> Result<(CompiledFlow, FlowInputs), String> {
    let plan = compile_with_overrides(file, overrides)?;
    let mut merged = file.variables.clone();
    merged.extend(overrides.clone());
    let mut inputs = FlowInputs::new();
    for (name, value) in merged {
        let value = FlowValue::from(value);
        let value = if postman_flow::kernel::sensitive_name(&name) {
            value.sensitive()
        } else {
            value
        };
        inputs.insert(crate::http_file::input_name(&name), value);
    }
    Ok((plan, inputs))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    use postman_http::{
        request::{Request, RequestBody},
        HttpError, HttpResponse,
    };

    use super::*;
    use crate::parse_http_file;

    #[derive(Clone)]
    struct FakeTransport {
        state: Arc<Mutex<FakeState>>,
    }

    struct FakeState {
        responses: VecDeque<Result<HttpResponse, HttpError>>,
        requests: Vec<Request>,
        options: Vec<RequestOptions>,
    }

    impl FakeTransport {
        fn new(responses: impl IntoIterator<Item = Result<HttpResponse, HttpError>>) -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    responses: responses.into_iter().collect(),
                    requests: Vec::new(),
                    options: Vec::new(),
                })),
            }
        }

        fn requests(&self) -> Vec<Request> {
            self.state
                .lock()
                .expect("fake transport state should not be poisoned")
                .requests
                .clone()
        }

        fn options(&self) -> Vec<RequestOptions> {
            self.state
                .lock()
                .expect("fake transport state should not be poisoned")
                .options
                .clone()
        }
    }

    impl HttpTransport for FakeTransport {
        async fn execute(
            &self,
            request: Request,
            options: RequestOptions,
        ) -> Result<HttpResponse, HttpError> {
            let mut state = self
                .state
                .lock()
                .expect("fake transport state should not be poisoned");
            state.requests.push(request);
            state.options.push(options);
            state
                .responses
                .pop_front()
                .expect("the fake transport must have one response per request")
        }
    }

    #[tokio::test]
    async fn builtin_variables_run_without_required_inputs() {
        let file = parse_http_file(
            "GET https://example.invalid/?ts={{$timestamp_ms}}\nX-Trace: {{$uuid}}\n\n### second\nGET https://example.invalid/?ts={{$timestamp}}\nX-Trace: {{$guid}}\n",
        ).unwrap();
        assert!(compile_http_file(&file)
            .unwrap()
            .typed_plan()
            .inputs()
            .is_empty());
        let transport =
            FakeTransport::new((0..2).map(|_| Ok(HttpResponse::new(200, vec![], "{}".into()))));
        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        assert!(report.success);
        let requests = transport.requests();
        assert!(
            requests[0]
                .url
                .rsplit_once('=')
                .unwrap()
                .1
                .parse::<u64>()
                .unwrap()
                > 1_000_000_000_000
        );
        assert!(
            requests[1]
                .url
                .rsplit_once('=')
                .unwrap()
                .1
                .parse::<u64>()
                .unwrap()
                < 100_000_000_000
        );
        assert_eq!(requests[0].headers[0].1.len(), 36);
        assert_eq!(requests[1].headers[0].1.len(), 36);
        assert_ne!(requests[0].headers[0].1, requests[1].headers[0].1);
    }

    #[tokio::test]
    async fn explicitly_declared_builtin_defaults_remain_overridable() {
        let file = parse_http_file(
            "@$timestamp_ms = 1234\n\nGET https://example.invalid/?ts={{$timestamp_ms}}\n",
        )
        .unwrap();
        let transport = FakeTransport::new([Ok(HttpResponse::new(200, vec![], "{}".into()))]);
        let report = HeadlessRunner::new(transport.clone())
            .run(
                &file,
                &BTreeMap::from([("$timestamp_ms".into(), "5678".into())]),
            )
            .await
            .unwrap();
        assert!(report.success);
        assert_eq!(
            transport.requests()[0].url,
            "https://example.invalid/?ts=5678"
        );
    }

    #[tokio::test]
    async fn plain_http_preserves_json_numbers_without_interpreting_capture_keys() {
        let file = parse_http_file(
            r#"# @capture data = jsonpath "$.data"
GET https://example.test/
"#,
        )
        .unwrap();
        let payload = serde_json::json!({"data":[1.25,u64::MAX,{"$flow":"decimal","value":"1.5"}]});
        let transport =
            FakeTransport::new([Ok(HttpResponse::new(200, vec![], payload.to_string()))]);
        let report = HeadlessRunner::new(transport)
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        let json = serde_json::to_value(report).unwrap();
        assert_eq!(json["outputs"], payload);
        assert_eq!(json.as_object().unwrap().len(), 4);
        for key in ["success", "requests", "outputs", "redacted_outputs"] {
            assert!(json.get(key).is_some());
        }
    }

    #[tokio::test]
    async fn plain_http_masks_datasource_secrets_in_labels_checks_and_captures() {
        let file = parse_http_file(
            r#"# @name fetch_canary
# @assert jsonpath "$.canary" == 7
# @capture canary = jsonpath "$.canary"
# @capture echoed = jsonpath "$.echoed"
GET https://example.test/labels
"#,
        )
        .unwrap();
        let (plan, inputs) = prepare_http_file(&file, &BTreeMap::new()).unwrap();
        let config = postman_flow::multi::DatasourceConfig::load(
            &[],
            &["db={dialect: postgres, url: 'postgres://reader:canary@host.invalid/db'}".into()],
        )
        .unwrap();
        let transport = FakeTransport::new([Ok(HttpResponse::new(
            200,
            vec![],
            r#"{"canary":7,"echoed":"canary"}"#.into(),
        ))]);
        let report = crate::run_flow_plan_with_datasources(
            transport,
            plan,
            inputs,
            RequestOptions::default(),
            Some(config.runtime()),
        )
        .await
        .unwrap();
        assert!(report.success);
        assert_eq!(report.requests[0].name, "[REDACTED]");
        assert_eq!(report.requests[0].assertions[0].expression, "[REDACTED]");
        assert_eq!(report.outputs["[REDACTED]"], 7);
        assert_eq!(report.outputs["echoed"], "[REDACTED]");
        assert_eq!(report.redacted_outputs, ["echoed"]);
        assert!(!serde_json::to_string(&report).unwrap().contains("canary"));
    }

    #[tokio::test]
    async fn captured_json_value_is_bound_into_the_next_typed_request() {
        let file = parse_http_file(
            r#"
@host = https://example.com
@secret = do-not-print-this

### Seed
# @name seed
# @assert status == 200
# @capture correlation_id = jsonpath "$.uuid"
GET {{host}}/uuid

### Echo
# @name echo
# @assert status == 200
# @assert jsonpath "$.json.correlation_id" == "{{correlation_id}}"
POST {{host}}/anything/{{correlation_id}}
Content-Type: application/json
Authorization: Bearer {{secret}}

{"correlation_id":"{{correlation_id}}"}
"#,
        )
        .expect("the flow fixture should parse");
        let transport = FakeTransport::new([
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                r#"{"uuid":"flow-123"}"#.to_owned(),
            )),
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                r#"{"json":{"correlation_id":"flow-123"}}"#.to_owned(),
            )),
        ]);

        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .expect("the compiled .http file should run");

        assert!(report.success, "{report:#?}");
        assert_eq!(report.requests.len(), 2);
        assert_eq!(report.requests[0].captures, ["correlation_id"]);
        for request in &report.requests {
            assert_eq!(
                serde_json::to_value(request).unwrap()["assertions"][0],
                serde_json::json!({"expression": "status == 200", "success": true, "message": null})
            );
        }
        let requests = transport.requests();
        assert_eq!(requests[1].url, "https://example.com/anything/flow-123");
        assert_eq!(
            requests[1].body,
            RequestBody::Json(r#"{"correlation_id":"flow-123"}"#.to_owned())
        );
        let serialized = serde_json::to_string(&report).expect("the report should serialize");
        assert!(!serialized.contains("do-not-print-this"));
        assert_eq!(
            report.outputs["correlation_id"],
            serde_json::json!("flow-123")
        );
        assert!(report.redacted_outputs.is_empty());
    }

    #[tokio::test]
    async fn cursor_pagination_example_reuses_the_latest_cursor() {
        let file = parse_http_file(include_str!("../examples/cursor-pagination.http"))
            .expect("the cursor pagination example should parse");
        let transport = FakeTransport::new([
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                r#"{"items":[1,2],"next_cursor":"page-2"}"#.to_owned(),
            )),
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                r#"{"items":[3,4],"next_cursor":"page-3"}"#.to_owned(),
            )),
            Ok(HttpResponse::new(
                200,
                Vec::new(),
                r#"{"items":[5],"next_cursor":null}"#.to_owned(),
            )),
        ]);

        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .expect("the cursor pagination example should run");

        assert!(report.success, "{report:#?}");
        let requests = transport.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].url, "https://example.invalid/items");
        assert_eq!(
            requests[1].url,
            "https://example.invalid/items?cursor=page-2"
        );
        assert_eq!(
            requests[2].url,
            "https://example.invalid/items?cursor=page-3"
        );
        assert_eq!(report.outputs["cursor"], serde_json::json!("page-3"));
    }

    #[tokio::test]
    async fn a_failed_assertion_stops_the_remaining_flow() {
        let file = parse_http_file(
            "### first\n# @assert status == 201\nGET https://example.com/first\n\n### second\nGET https://example.com/second\n",
        )
        .expect("the failure fixture should parse");
        let transport = FakeTransport::new([
            Ok(HttpResponse::new(200, Vec::new(), String::new())),
            Ok(HttpResponse::new(200, Vec::new(), String::new())),
        ]);

        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .expect("assertion failures are a run report, not a compile error");

        assert!(!report.success);
        assert_eq!(report.requests.len(), 1);
        assert_eq!(transport.requests().len(), 1);
        assert!(!report.requests[0].assertions[0].success);
    }

    #[tokio::test]
    async fn nested_file_variables_are_expanded_against_overrides() {
        let file = parse_http_file(
            "@base = https://example.com\n@url = {{base}}/anything\n# @assert status == 200\nGET {{url}}\n",
        )
        .expect("the nested variable fixture should parse");
        let transport = FakeTransport::new([Ok(HttpResponse::new(200, Vec::new(), String::new()))]);
        let overrides = BTreeMap::from([("base".to_owned(), "https://other.test".to_owned())]);

        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &overrides)
            .await
            .expect("nested file variables should compile");

        assert!(report.success, "{report:#?}");
        assert_eq!(transport.requests()[0].url, "https://other.test/anything");
    }

    #[tokio::test]
    async fn overrides_replace_nested_file_variables_everywhere_they_are_referenced() {
        let file = parse_http_file(
            "@base = https://example.com\n@url = {{base}}/original\n@alias = {{url}}/child\n# @assert body contains {{url}}\nPOST {{alias}}\nX-Target: {{url}}\nContent-Type: application/json\n\n{\"url\":\"{{url}}\"}\n",
        ).unwrap();
        let original = file.clone();
        let replacement = "https://other.test/replacement";
        let transport =
            FakeTransport::new([Ok(HttpResponse::new(200, vec![], replacement.into()))]);
        let overrides = BTreeMap::from([("url".into(), replacement.into())]);
        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &overrides)
            .await
            .unwrap();

        assert!(report.success, "{report:#?}");
        let requests = transport.requests();
        assert_eq!(requests[0].url, format!("{replacement}/child"));
        assert!(requests[0]
            .headers
            .contains(&("X-Target".into(), replacement.into())));
        assert_eq!(
            requests[0].body,
            RequestBody::Json(format!("{{\"url\":\"{replacement}\"}}"))
        );
        assert_eq!(
            file, original,
            "run overrides must not modify the source file"
        );
    }

    #[tokio::test]
    async fn overriding_a_cyclic_file_variable_removes_its_unused_definition() {
        let file = parse_http_file("@url = {{url}}\nGET {{url}}\n").unwrap();
        let transport = FakeTransport::new([Ok(HttpResponse::new(200, vec![], String::new()))]);
        let report = HeadlessRunner::new(transport.clone())
            .run(
                &file,
                &BTreeMap::from([("url".into(), "https://example.test/".into())]),
            )
            .await
            .unwrap();
        assert!(report.success);
        assert_eq!(transport.requests()[0].url, "https://example.test/");
    }

    #[tokio::test]
    async fn override_values_remain_literal_even_when_they_contain_template_syntax() {
        let file = parse_http_file(
            "@base = default\n@nested = {{base}}\nGET https://example.test/\nX-Value: {{nested}}\n",
        )
        .unwrap();
        let transport = FakeTransport::new([Ok(HttpResponse::new(200, vec![], String::new()))]);
        let report = HeadlessRunner::new(transport.clone())
            .run(
                &file,
                &BTreeMap::from([("nested".into(), "literal {{nested}}".into())]),
            )
            .await
            .unwrap();
        assert!(report.success);
        assert_eq!(
            transport.requests()[0].headers,
            [("X-Value".into(), "literal {{nested}}".into())]
        );
    }

    #[tokio::test]
    async fn cyclic_file_variables_are_compile_errors() {
        let file = parse_http_file("@cycle = {{cycle}}\nGET {{cycle}}\n")
            .expect("cyclic source should parse");
        let transport = FakeTransport::new([]);
        let error = HeadlessRunner::new(transport)
            .run(&file, &BTreeMap::new())
            .await
            .expect_err("cycles must fail before any request");
        assert!(error.contains("cycle"), "{error}");
    }

    #[tokio::test]
    async fn expected_timeout_is_a_passing_step_and_request_options_are_local() {
        let file = parse_http_file(
            "### timeout\n# @timeout-ms 25\n# @redirect no-follow\n# @max-redirects 2\n# @assert error == timeout\nGET https://example.com/slow\n\n### next\n# @assert status == 200\nGET https://example.com/next\n",
        )
        .expect("expected-error flow should parse");
        let transport = FakeTransport::new([
            Err(HttpError::Timeout { timeout_ms: 25 }),
            Ok(HttpResponse::new(200, Vec::new(), String::new())),
        ]);

        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .expect("expected-error flow should compile");

        assert!(report.success, "{report:#?}");
        assert_eq!(report.requests.len(), 2);
        assert!(report.requests[0].error.is_none());
        assert_eq!(transport.options()[0].timeout_ms, Some(25));
        assert_eq!(
            transport.options()[0].redirect_policy,
            postman_http::request::RedirectPolicy::DoNotFollow
        );
        assert_eq!(transport.options()[0].max_redirect_hops, 2);
        assert_eq!(transport.options()[1], RequestOptions::default());
    }

    #[tokio::test]
    async fn trailing_comment_and_directive_after_headers_send_no_body() {
        let file = parse_http_file(
            "POST https://example.test/send\nX-Demo: 1\n// local note\n# @assert status == 200\n",
        )
        .expect("a request ending in a comment and a directive should parse");
        let transport = FakeTransport::new([Ok(HttpResponse::new(200, Vec::new(), String::new()))]);

        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .expect("the request should compile");

        assert!(report.success, "{report:#?}");
        assert_eq!(report.requests[0].assertions.len(), 1);
        let sent = transport.requests();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].body, RequestBody::None);
        assert!(sent[0]
            .headers
            .iter()
            .any(|(name, value)| name == "X-Demo" && value == "1"));
    }

    #[tokio::test]
    async fn unexpected_error_kind_fails_and_stops_the_flow() {
        let file = parse_http_file("# @assert error == timeout\nGET https://example.com/failure\n")
            .expect("expected-error flow should parse");
        let transport = FakeTransport::new([Err(HttpError::network("offline"))]);

        let report = HeadlessRunner::new(transport)
            .run(&file, &BTreeMap::new())
            .await
            .expect("unexpected transport errors are a run report");

        assert!(!report.success);
        assert!(!report.requests[0].assertions[0].success);
        assert!(report.requests[0]
            .error
            .as_deref()
            .unwrap()
            .contains("network"));
    }

    #[tokio::test]
    async fn redirect_assertion_counts_only_redirect_responses() {
        use postman_http::response::RedirectHop;

        let file = parse_http_file(
            "# @assert status == 200\n# @assert redirects == 2\nGET https://example.com/start\n",
        )
        .expect("redirect assertion should parse");
        let response = HttpResponse::new(200, Vec::new(), String::new()).with_redirect_chain(vec![
            RedirectHop::new(302, "https://example.com/start", Some("/middle")),
            RedirectHop::new(307, "https://example.com/middle", Some("/end")),
            RedirectHop::terminal(200, "https://example.com/end"),
        ]);
        let transport = FakeTransport::new([Ok(response)]);

        let report = HeadlessRunner::new(transport)
            .run(&file, &BTreeMap::new())
            .await
            .expect("redirect assertion should compile");

        assert!(report.success, "{report:#?}");
    }

    #[tokio::test]
    async fn header_existence_assertion_is_case_insensitive() {
        let file =
            parse_http_file("# @assert header \"etag\" exists\nGET https://example.com/resource\n")
                .expect("header assertion should parse");
        let transport = FakeTransport::new([Ok(HttpResponse::new(
            200,
            vec![("ETag".to_owned(), "dynamic-value".to_owned())],
            String::new(),
        ))]);

        let report = HeadlessRunner::new(transport)
            .run(&file, &BTreeMap::new())
            .await
            .expect("header assertion should compile");

        assert!(report.success, "{report:#?}");
    }

    #[tokio::test]
    async fn login_capture_becomes_private_when_used_as_a_later_bearer_token() {
        let file = parse_http_file(
            r#"
# @capture ticket = jsonpath "$.id"
GET https://example.test/login

###
GET https://example.test/profile
Authorization: Bearer {{ticket}}
"#,
        )
        .unwrap();
        let transport = FakeTransport::new([
            Ok(HttpResponse::new(
                200,
                vec![],
                r#"{"id":"CRED-CANARY"}"#.into(),
            )),
            Ok(HttpResponse::new(200, vec![], "{}".into())),
        ]);
        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(transport.requests()[1].headers[0].1, "Bearer CRED-CANARY");
        assert!(report.success);
        assert_eq!(report.outputs["ticket"], "[REDACTED]");
        assert_eq!(report.redacted_outputs, ["ticket"]);
        assert!(!format!("{report:?}").contains("CANARY"));
        assert!(!serde_json::to_string(&report).unwrap().contains("CANARY"));
    }

    #[tokio::test]
    async fn late_credential_discovery_masks_earlier_labels_without_reordering_captures() {
        let file = parse_http_file(
            r#"
# @name fetch_CANARY
# @capture z = jsonpath "$.id"
# @capture field_CANARY = jsonpath "$.field_CANARY"
# @capture a = jsonpath "$.value"
# @assert jsonpath "$.field_CANARY" == 9
GET https://example.test/login

###
GET https://example.test/profile
Authorization: Bearer {{z}}
"#,
        )
        .unwrap();
        let transport = FakeTransport::new([
            Ok(HttpResponse::new(
                200,
                vec![],
                r#"{"id":"CANARY","field_CANARY":9,"value":7}"#.into(),
            )),
            Ok(HttpResponse::new(200, vec![], "{}".into())),
        ]);
        let report = HeadlessRunner::new(transport)
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        assert!(report.success);
        assert_eq!(report.requests[0].captures, ["z", "[REDACTED]", "a"]);
        assert_eq!(report.outputs["[REDACTED]"], 9);
        assert_eq!(report.outputs["a"], 7);
        assert!(!serde_json::to_string(&report).unwrap().contains("CANARY"));
    }

    #[tokio::test]
    async fn expanded_credential_aliases_protect_neutral_headers_overrides_and_recaptures() {
        let file = parse_http_file(
            r#"
@part = CANARY
@token = prefix-{{part}}
@alias = {{token}}

# @capture echoed = jsonpath "$.echo"
GET https://example.test/
X-Trace: label-{{alias}}

###
# @capture echoed = jsonpath "$.echo"
GET https://example.test/again
X-Other: {{echoed}}
"#,
        )
        .unwrap();
        for (overrides, expected) in [
            (BTreeMap::new(), "prefix-CANARY"),
            (
                BTreeMap::from([("part".into(), "OTHER".into())]),
                "prefix-OTHER",
            ),
            (
                BTreeMap::from([("token".into(), "REPLACED".into())]),
                "REPLACED",
            ),
        ] {
            let response = HttpResponse::new(
                200,
                vec![],
                serde_json::json!({"echo":expected}).to_string(),
            );
            let transport = FakeTransport::new([Ok(response.clone()), Ok(response)]);
            let report = HeadlessRunner::new(transport.clone())
                .run(&file, &overrides)
                .await
                .unwrap();
            assert!(report.success);
            assert_eq!(
                transport.requests()[0].headers[0].1,
                format!("label-{expected}")
            );
            assert_eq!(transport.requests()[1].headers[0].1, expected);
            assert_eq!(report.outputs["echoed"], "[REDACTED]");
            assert!(!serde_json::to_string(&report).unwrap().contains(expected));
        }
    }

    #[tokio::test]
    async fn mixed_request_preserves_public_capture_aliases_in_the_final_report() {
        let file = parse_http_file(
            r#"
@token = CANARY
# @capture page = jsonpath "$.page"
# @capture order = jsonpath "$.order"
# @capture echo = jsonpath "$.echo"
GET https://example.test/

###
POST https://example.test/?page=1&token={{token}}
Content-Type: application/json

{"page":1,"note":"{{token}}"}
"#,
        )
        .unwrap();
        let transport = FakeTransport::new([
            Ok(HttpResponse::success(
                r#"{"page":1,"order":"order-132","echo":"CANARY"}"#.into(),
            )),
            Ok(HttpResponse::success("{}".into())),
        ]);
        let report = HeadlessRunner::new(transport)
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        assert!(report.success);
        assert_eq!(report.outputs["page"], 1);
        assert_eq!(report.outputs["order"], "order-132");
        assert_eq!(report.outputs["echo"], "[REDACTED]");
        assert_eq!(report.redacted_outputs, ["echo"]);
    }

    #[tokio::test]
    async fn computed_credential_is_observed_from_the_exact_generated_parts() {
        #[derive(Clone)]
        struct Echo;
        impl HttpTransport for Echo {
            async fn execute(
                &self,
                request: Request,
                _: RequestOptions,
            ) -> Result<HttpResponse, HttpError> {
                let ticket = request.headers[0].1.strip_prefix("label-").unwrap();
                assert!(ticket.starts_with("prefix-"));
                Ok(HttpResponse::new(
                    200,
                    vec![],
                    serde_json::json!({"echo":ticket}).to_string(),
                ))
            }
        }
        let file = parse_http_file(
            r#"
@token = prefix-{{$uuid}}
@alias = label-{{token}}

# @capture echoed = jsonpath "$.echo"
GET https://example.test/
X-Trace: {{alias}}
"#,
        )
        .unwrap();
        let report = HeadlessRunner::new(Echo)
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        assert!(report.success);
        assert_eq!(report.outputs["echoed"], "[REDACTED]");
    }

    #[tokio::test]
    async fn complete_and_embedded_json_captures_retain_numbers_in_bodies_headers_and_checks() {
        let file = parse_http_file(
            r#"
# @capture data = jsonpath "$.data"
GET https://example.test/data

###
# @assert body contains {{data}}
# @assert header "X-Row" contains row={{data}}
POST https://example.test/send
Content-Type: application/json
X-Row: {{data}}

{{data}}

###
# @assert body contains row={{data}}
# @assert header "X-Row" contains {{data}}
POST https://example.test/send
Content-Type: application/json
X-Row: row={{data}}

{"row":{{data}}}
"#,
        )
        .unwrap();
        let mut data = serde_json::json!({"price":1.25,"id":9007199254740993_u64,"nested":[1.0,{"$flow":"int","value":"9"}]});
        // The kernel emits sorted object keys, including in preserve_order builds.
        data.sort_all_objects();
        let response = HttpResponse::new(
            200,
            vec![("X-Row".into(), format!("row={data}"))],
            format!("row={data}"),
        );
        let transport = FakeTransport::new([
            Ok(HttpResponse::new(
                200,
                vec![],
                serde_json::json!({"data":data}).to_string(),
            )),
            Ok(response.clone()),
            Ok(response),
        ]);
        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        assert!(report.success, "{report:?}");
        assert_eq!(report.outputs["data"], data);
        let requests = transport.requests();
        assert_eq!(requests[1].body, RequestBody::Json(data.to_string()));
        assert_eq!(
            requests[2].body,
            RequestBody::Json(serde_json::json!({"row":data}).to_string())
        );
        assert_eq!(requests[1].headers[1].1, data.to_string());
        assert_eq!(requests[2].headers[1].1, format!("row={data}"));
    }

    #[tokio::test]
    async fn plain_jsonpath_equality_distinguishes_integer_and_float_at_any_depth() {
        for (expected, actual, pass) in [
            ("1", "1.0", false),
            ("1.0", "1", false),
            ("1.0", "1.0", true),
            (r#"[{"n":1}]"#, r#"[{"n":1.0}]"#, false),
        ] {
            let file = parse_http_file(&format!(
                "# @assert jsonpath \"$.n\" == {expected}\nGET https://example.test/\n"
            ))
            .unwrap();
            let transport = FakeTransport::new([Ok(HttpResponse::new(
                200,
                vec![],
                format!(r#"{{"n":{actual}}}"#),
            ))]);
            let report = HeadlessRunner::new(transport)
                .run(&file, &BTreeMap::new())
                .await
                .unwrap();
            assert_eq!(report.success, pass, "{expected} vs {actual}");
        }
    }

    #[tokio::test]
    async fn unexpected_transport_failures_have_distinct_sanitized_categories() {
        let file = parse_http_file("GET https://example.test/").unwrap();
        for (error, label) in [
            (HttpError::EmptyUrl, "HTTP URL is empty"),
            (
                HttpError::InvalidRequest("CANARY".into()),
                "HTTP invalid request",
            ),
            (
                HttpError::InvalidResponse("CANARY".into()),
                "HTTP invalid response",
            ),
            (HttpError::Network("CANARY".into()), "HTTP network error"),
            (HttpError::Timeout { timeout_ms: 1 }, "HTTP timeout"),
            (
                HttpError::ResponseTooLarge {
                    limit_bytes: 1,
                    size_bytes: 2,
                },
                "HTTP response too large",
            ),
            (HttpError::Cancelled, "HTTP request cancelled"),
            (
                HttpError::RedirectLimitExceeded {
                    max_hops: 1,
                    chain: vec![],
                },
                "HTTP redirect limit exceeded",
            ),
        ] {
            let report = HeadlessRunner::new(FakeTransport::new([Err(error)]))
                .run(&file, &BTreeMap::new())
                .await
                .unwrap();
            assert!(!report.success);
            assert_eq!(report.requests[0].error.as_deref(), Some(label));
            assert!(!format!("{report:?}").contains("CANARY"));
        }
    }

    #[test]
    fn repeated_literal_variables_and_overrides_are_charged_per_occurrence() {
        let source = format!(
            "@piece = {}\n\nPOST https://example.test/\n\n{}",
            "p".repeat(200_000),
            "{{piece}}".repeat(90)
        );
        let file = parse_http_file(&source).unwrap();
        let err = file.to_document().err().unwrap();
        assert_eq!(err.line, 3);
        assert!(err.message.contains("16 MiB"));
        let small = BTreeMap::from([("piece".into(), "short".into())]);
        assert!(prepare_http_file(&file, &small).is_ok());
        let large = BTreeMap::from([("piece".into(), "x".repeat(200_000))]);
        assert!(prepare_http_file(&file, &large).is_err());
    }

    #[tokio::test]
    async fn repeated_captures_share_the_runtime_request_budget() {
        // Single field exceeding 16 MiB fails before materializing all repeated clones.
        let source = format!(
            "# @capture piece = jsonpath \"$.piece\"\nGET https://example.test/\n###\nPOST https://example.test/\n\n{}",
            "{{piece}}".repeat(90)
        );
        let body = serde_json::json!({"piece":"a".repeat(200_000)});
        let transport = FakeTransport::new([Ok(HttpResponse::success(body.to_string()))]);
        let report = HeadlessRunner::new(transport.clone())
            .run(&parse_http_file(&source).unwrap(), &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(transport.requests().len(), 1);
        assert_eq!(
            report.requests[1].error.as_deref(),
            Some("reads.body: expression result byte budget exceeded")
        );

        // Separate fields each under 16 MiB still fail the shared 16 MiB request budget.
        let split_source = format!(
            "# @capture piece = jsonpath \"$.piece\"\nGET https://example.test/\n###\nPOST https://example.test/\nX-Pad: {}\n\n{}",
            "{{piece}}".repeat(45),
            "{{piece}}".repeat(45)
        );
        let transport = FakeTransport::new([Ok(HttpResponse::success(body.to_string()))]);
        let report = HeadlessRunner::new(transport.clone())
            .run(&parse_http_file(&split_source).unwrap(), &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(transport.requests().len(), 1);
        assert_eq!(
            report.requests[1].error.as_deref(),
            Some("expanded request exceeds 16 MiB")
        );
    }

    #[tokio::test]
    async fn generated_json_escaping_does_not_limit_plain_http_bodies() {
        let body = "\\".repeat(1_100_000);
        let file = parse_http_file(&format!("POST https://example.test/\n\n{body}")).unwrap();
        let transport = FakeTransport::new([Ok(HttpResponse::new(200, vec![], String::new()))]);
        let report = HeadlessRunner::new(transport.clone())
            .run(&file, &BTreeMap::new())
            .await
            .unwrap();
        assert!(report.success);
        assert_eq!(transport.requests()[0].body, RequestBody::Raw(body));

        let source = format!(
            "@piece = {}{{{{fragment}}}}\n\nPOST https://example.test/\n\n{}",
            "p".repeat(200_000),
            "{{piece}}".repeat(90)
        );
        let file = parse_http_file(&source).unwrap();
        let error = file.to_document().err().unwrap();
        assert_eq!(error.line, 3);
        assert!(error.message.contains("16 MiB"));
    }
}
