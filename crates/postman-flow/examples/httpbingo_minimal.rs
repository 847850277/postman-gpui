#[path = "support/run.rs"]
mod runner;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let plan = runner::compile_http(include_str!("flows/httpbingo_minimal.http.yml"))?;
    runner::run_live(plan, Default::default()).await
}

// Retain the original programmatic v1 definition for compatibility tests.
#[cfg(test)]
use postman_flow::{
    FlowDefinition, FlowInputSpec, HttpRequestTemplate, HttpStepDefinition, JsonTemplate,
    ResponseCheck, ResponseExport, TemplatePart, TextTemplate,
};
#[cfg(test)]
use postman_http::request::HttpMethod;

#[cfg(test)]
pub(crate) fn httpbingo_definition() -> FlowDefinition {
    FlowDefinition {
        name: "httpbingo-minimal".to_owned(),
        inputs: vec![
            FlowInputSpec::with_default("host", "https://httpbingo.org"),
            FlowInputSpec::with_default("client", "postman-flow-headless"),
        ],
        steps: vec![
            HttpStepDefinition::new(
                "generate-correlation-id",
                "Generate a correlation id",
                HttpRequestTemplate::new(
                    HttpMethod::GET,
                    TextTemplate::parts([
                        TemplatePart::input("host"),
                        TemplatePart::literal("/uuid"),
                    ]),
                )
                .header(
                    TextTemplate::literal("Accept"),
                    TextTemplate::literal("application/json"),
                ),
            )
            .check(ResponseCheck::StatusEquals(200))
            .export(ResponseExport::json("correlation_id", "$.uuid")),
            HttpStepDefinition::new(
                "echo-http-request",
                "Reuse the correlation id",
                HttpRequestTemplate::new(
                    HttpMethod::POST,
                    TextTemplate::parts([
                        TemplatePart::input("host"),
                        TemplatePart::literal("/anything/headless-e2e/"),
                        TemplatePart::step_output("generate-correlation-id", "correlation_id"),
                    ]),
                )
                .header(
                    TextTemplate::literal("Accept"),
                    TextTemplate::literal("application/json"),
                )
                .header(
                    TextTemplate::literal("Content-Type"),
                    TextTemplate::literal("application/json"),
                )
                .json_value_body(JsonTemplate::object([
                    ("client", JsonTemplate::input("client")),
                    (
                        "correlation_id",
                        JsonTemplate::step_output("generate-correlation-id", "correlation_id"),
                    ),
                ])),
            )
            .check(ResponseCheck::StatusEquals(200))
            .check(ResponseCheck::JsonValueEquals {
                path: "$.method".to_owned(),
                expected: JsonTemplate::literal("POST"),
            })
            .check(ResponseCheck::JsonValueEquals {
                path: "$.json.client".to_owned(),
                expected: JsonTemplate::input("client"),
            })
            .check(ResponseCheck::JsonValueEquals {
                path: "$.json.correlation_id".to_owned(),
                expected: JsonTemplate::step_output("generate-correlation-id", "correlation_id"),
            }),
        ],
        outputs: Vec::new(),
    }
}

#[test]
fn legacy_yaml_compiles_to_the_same_plan_as_the_rust_definition() {
    let document =
        postman_flow::parse_flow_yaml(include_str!("../tests/fixtures/v1/httpbingo_minimal.yml"))
            .unwrap();
    let environment = postman_flow::CompileEnvironment::default();
    let native = postman_flow::compile_flow(&document.flow, &document.apis, &environment).unwrap();
    let constructed = postman_flow::compile_flow(
        &httpbingo_definition(),
        &postman_flow::ApiCatalog::new(),
        &environment,
    )
    .unwrap();
    assert_eq!(native, constructed);
    let saved = postman_flow::write_flow_yaml(&document).unwrap();
    assert_eq!(postman_flow::parse_flow_yaml(&saved).unwrap(), document);
}
