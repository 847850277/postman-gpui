#[path = "support/run.rs"]
mod runner;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let plan = runner::compile_http(include_str!("flows/httpbingo_order_chain.http.yml"))?;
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
pub(crate) fn order_business_chain_definition() -> FlowDefinition {
    FlowDefinition {
        name: "order-business-chain-simulation".to_owned(),
        // 1. 全局入参配置
        inputs: vec![
            FlowInputSpec::with_default("host", "https://httpbingo.org"),
            FlowInputSpec::with_default("customer", "张三"),
            FlowInputSpec::with_default("school", "实验小学"),
        ],
        steps: vec![
            // ==============================================================
            // 步骤 1: 模拟登录，生成并获取 Token
            // ==============================================================
            HttpStepDefinition::new(
                "step-login",
                "1. 用户登录（获取 Token）",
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
            // 关键：从 httpbingo 返回的 {"uuid": "..."} 中导出 auth_token
            .export(ResponseExport::json("auth_token", "$.uuid").sensitive()),
            // ==============================================================
            // 步骤 2: 模拟订单筛选（筛选张三在实验小学的订单）
            // ==============================================================
            HttpStepDefinition::new(
                "step-filter-orders",
                "2. 筛选指定客户和学校的订单",
                HttpRequestTemplate::new(
                    HttpMethod::POST,
                    TextTemplate::parts([
                        TemplatePart::input("host"),
                        TemplatePart::literal("/anything/orders/query"),
                    ]),
                )
                // 鉴权头注入步骤 1 的 Token
                .header(
                    TextTemplate::literal("Authorization"),
                    TextTemplate::parts([
                        TemplatePart::literal("Bearer "),
                        TemplatePart::step_output("step-login", "auth_token"),
                    ]),
                )
                .header(
                    TextTemplate::literal("Content-Type"),
                    TextTemplate::literal("application/json"),
                )
                .json_value_body(JsonTemplate::object([
                    ("customer", JsonTemplate::input("customer")),
                    ("school", JsonTemplate::input("school")),
                    ("order_id", JsonTemplate::literal("ORD-2026-999")),
                ])),
            )
            .check(ResponseCheck::StatusEquals(200))
            // 关键：从 httpbingo 回显的 $.json.order_id 提取订单号，导出给步骤 3
            .export(ResponseExport::json("target_order_id", "$.json.order_id")),
            // ==============================================================
            // 步骤 3: 模拟关联订单提交下单
            // ==============================================================
            HttpStepDefinition::new(
                "step-place-order",
                "3. 关联前序订单提交新订单",
                HttpRequestTemplate::new(
                    HttpMethod::POST,
                    TextTemplate::parts([
                        TemplatePart::input("host"),
                        TemplatePart::literal("/anything/orders/submit"),
                    ]),
                )
                // 复用步骤 1 的 Token
                .header(
                    TextTemplate::literal("Authorization"),
                    TextTemplate::parts([
                        TemplatePart::literal("Bearer "),
                        TemplatePart::step_output("step-login", "auth_token"),
                    ]),
                )
                .header(
                    TextTemplate::literal("Content-Type"),
                    TextTemplate::literal("application/json"),
                )
                .json_value_body(JsonTemplate::object([
                    (
                        "source_order_id",
                        JsonTemplate::step_output("step-filter-orders", "target_order_id"),
                    ),
                    ("target_school", JsonTemplate::input("school")),
                    ("customer_name", JsonTemplate::input("customer")),
                ])),
            )
            // 断言 1：状态码必须为 200
            .check(ResponseCheck::StatusEquals(200))
            // 断言 2：验证步骤 2 的订单号是否正确注入到步骤 3 的请求体中
            .check(ResponseCheck::JsonValueEquals {
                path: "$.json.source_order_id".to_owned(),
                expected: JsonTemplate::step_output("step-filter-orders", "target_order_id"),
            })
            .check(ResponseCheck::JsonValueEquals {
                path: "$.json.target_school".to_owned(),
                expected: JsonTemplate::input("school"),
            }),
        ],
        outputs: Vec::new(),
    }
}

#[test]
fn legacy_yaml_compiles_to_the_same_plan_as_the_rust_definition() {
    let document = postman_flow::parse_flow_yaml(include_str!(
        "../tests/fixtures/v1/httpbingo_order_chain.yml"
    ))
    .unwrap();
    let environment = postman_flow::CompileEnvironment::default();
    let native = postman_flow::compile_flow(&document.flow, &document.apis, &environment).unwrap();
    let constructed = postman_flow::compile_flow(
        &order_business_chain_definition(),
        &postman_flow::ApiCatalog::new(),
        &environment,
    )
    .unwrap();
    assert_eq!(native, constructed);
    let saved = postman_flow::write_flow_yaml(&document).unwrap();
    assert_eq!(postman_flow::parse_flow_yaml(&saved).unwrap(), document);
}
