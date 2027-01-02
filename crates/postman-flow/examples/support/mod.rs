use postman_flow::{
    execute_flow, BodyTemplate, FlowDefinition, FlowEvent, FlowInputs, FlowSessionEnvironment,
    HttpRequestTemplate, HttpStepDefinition, JsonTemplate, ResponseCheck, TemplatePart,
    TextTemplate,
};
use postman_http::request::HttpMethod;

mod compile;
pub use compile::compile_example;

pub fn json_request(
    id: &str,
    method: HttpMethod,
    path: &str,
    body: JsonTemplate,
) -> HttpStepDefinition {
    let mut step = request(id, method, path);
    step.request
        .as_inline_mut()
        .expect("request helper constructs inline HTTP")
        .body = BodyTemplate::JsonValue(body);
    step
}

/// Shared HTTPBingo wiring; plans contain the examples' actual orchestration logic.
pub fn request(id: &str, method: HttpMethod, path: &str) -> HttpStepDefinition {
    HttpStepDefinition::new(
        id,
        id,
        HttpRequestTemplate::new(
            method,
            TextTemplate::parts([TemplatePart::input("host"), TemplatePart::literal(path)]),
        )
        .header(
            TextTemplate::literal("Accept"),
            TextTemplate::literal("application/json"),
        )
        .header(
            TextTemplate::literal("Content-Type"),
            TextTemplate::literal("application/json"),
        ),
    )
    .check(ResponseCheck::StatusEquals(200))
}

pub fn equals(path: &str, expected: JsonTemplate) -> ResponseCheck {
    ResponseCheck::JsonValueEquals {
        path: path.into(),
        expected,
    }
}

mod httpbingo;

pub mod testing {
    pub use super::httpbingo::{body, HttpBingoFixture};
    use super::*;
    use futures::TryStreamExt;
    use postman_flow::FlowError;

    pub async fn run(
        plan: FlowDefinition,
        inputs: FlowInputs,
        transport: HttpBingoFixture,
    ) -> Result<Vec<FlowEvent>, FlowError> {
        let compiled = compile_example(&plan).expect("example definition should compile");
        execute_flow(compiled, transport, FlowSessionEnvironment::new(inputs))?
            .try_collect()
            .await
    }
}
