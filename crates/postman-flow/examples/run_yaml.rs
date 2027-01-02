//! Compile or run a standalone HTTP Flow with the versioned library API.
//! Use `postman-g check` or `postman-g run` for suites and includes.
#[path = "support/run.rs"]
mod runner;

use std::{collections::BTreeMap, env, fs};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("postman_flow=debug,info")),
        )
        .init();

    let mut args = env::args().skip(1);
    let path = args
        .next()
        .ok_or("usage: run_yaml FILE.http.yml [--check] [--input NAME=JSON_OR_TEXT]...")?;
    let mut check_only = false;
    let mut inputs = BTreeMap::new();
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--check" => check_only = true,
            "--input" => {
                let binding = args.next().ok_or("--input requires NAME=JSON_OR_TEXT")?;
                let (name, value) = binding
                    .split_once('=')
                    .ok_or("--input requires NAME=JSON_OR_TEXT")?;
                if name.is_empty() || inputs.contains_key(name) {
                    return Err("input names must be nonempty and cannot be repeated".into());
                }
                let value = serde_json::from_str(value)
                    .unwrap_or_else(|_| serde_json::Value::String(value.into()));
                inputs.insert(name.to_owned(), value);
            }
            _ => return Err(format!("unknown option '{argument}'").into()),
        }
    }
    let plan = runner::compile_http(&fs::read_to_string(&path)?)
        .map_err(|error| format!("{path}: {error}"))?;
    if check_only {
        println!("OK: {} ({} steps)", plan.name(), plan.step_count());
        return Ok(());
    }
    runner::run_live(plan, inputs).await
}

#[cfg(test)]
#[path = "support/httpbingo.rs"]
mod httpbingo;

#[cfg(test)]
mod tests {
    use super::{
        httpbingo::{body, HttpBingoFixture},
        runner,
    };
    use postman_http::request::{HttpMethod, Request};
    use serde_json::{json, Value};
    use std::collections::BTreeMap;

    async fn run_example(
        scenario: &str,
        inputs: BTreeMap<String, Value>,
        count: usize,
    ) -> Vec<Request> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("examples/flows/httpbingo_{scenario}.http.yml"));
        let plan = runner::compile_http(&std::fs::read_to_string(path).unwrap()).unwrap();
        let transport = HttpBingoFixture::default();
        runner::run_with_transport(plan, inputs, transport.clone())
            .await
            .unwrap_or_else(|e| panic!("{scenario}: {e}"));
        let requests = transport.requests();
        assert_eq!(requests.len(), count, "{scenario}");
        requests
    }

    #[tokio::test]
    async fn httpbingo_examples_execute_offline_with_default_inputs() {
        for (scenario, count) in [
            ("minimal", 2),
            ("order_chain", 3),
            ("multi_hop", 5),
            ("catalog", 2),
            ("loops", 3),
            ("branching", 3),
        ] {
            run_example(scenario, BTreeMap::new(), count).await;
        }
    }

    #[tokio::test]
    async fn json_values_send_decimal_strings_even_with_an_integer_override() {
        for (inputs, expected) in [
            (BTreeMap::new(), "19.95"),
            (BTreeMap::from([("decimal".into(), json!(20))]), "20"),
        ] {
            let requests = run_example("json_values", inputs, 2).await;
            let sent = body(&requests[0]);
            assert_eq!(sent["decimal"], expected);
            assert_eq!(sent["integer"], 42);
            assert_eq!(sent["numeric_string"], "00123");
            assert_eq!(body(&requests[1])["fields"], sent);
        }
    }

    #[tokio::test]
    async fn dynamic_chain_authorizes_each_post_and_dispatches_the_combined_payload() {
        let requests = run_example("dynamic_chain", BTreeMap::new(), 8).await;
        for request in &requests {
            let auth: Vec<_> = request
                .headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                .map(|(_, value)| value.as_str())
                .collect();
            if request.method == HttpMethod::POST {
                assert_eq!(auth, ["Bearer 00000000-0000-4000-8000-000000000001"]);
            } else {
                assert!(auth.is_empty());
            }
        }
        let order_id = "00000000-0000-4000-8000-000000000002";
        let payment_id = "00000000-0000-4000-8000-000000000003";
        let receipt_id = "00000000-0000-4000-8000-000000000004";
        assert_eq!(
            requests[7].url,
            "https://httpbingo.org/anything/flow/dispatch"
        );
        assert_eq!(
            body(&requests[7]),
            json!({
                "address": "实验小学\n二楼\\东侧",
                "order": {
                    "order_id": order_id, "customer": "张\"三\"", "quantity": 2,
                    "amount_minor": 129900, "metadata": {"gift": false, "note": null}
                },
                "payment": {
                    "order_id": order_id, "payment_id": payment_id, "amount_minor": 129900
                },
                "settlement": {
                    "order_id": order_id, "payment_id": payment_id, "receipt_id": receipt_id
                }
            })
        );
    }

    #[tokio::test]
    async fn branching_notifies_only_the_selected_action_and_invoice() {
        for (status, branch, action, invoice) in [
            (1, "reminder", "SEND_REMINDER_SMS", "INV-PENDING-000"),
            (2, "fulfill", "SHIP_IMMEDIATELY", "INV-PAID-999"),
            (9, "audit", "LOG_UNKNOWN_STATUS", "INV-AUDIT-NONE"),
        ] {
            let inputs = BTreeMap::from([("status".into(), json!(status))]);
            let requests = run_example("branching", inputs, 3).await;
            assert_eq!(body(&requests[0])["status"], status);
            assert_eq!(
                requests[1].url,
                format!("https://httpbingo.org/anything/{branch}")
            );
            assert_eq!(requests[2].url, "https://httpbingo.org/anything/notify");
            assert_eq!(
                body(&requests[2]),
                json!({
                    "order_id": "ORD-2026-8888",
                    "resolved_action": action,
                    "resolved_invoice": invoice
                })
            );
        }
    }

    #[tokio::test]
    async fn failed_status_stops_the_v2_chain() {
        let plan = runner::compile_http(include_str!("flows/httpbingo_minimal.http.yml")).unwrap();
        let transport = HttpBingoFixture::default();
        transport.fail_on_request(0);
        assert!(
            runner::run_with_transport(plan, Default::default(), transport.clone())
                .await
                .is_err()
        );
        assert_eq!(transport.requests().len(), 1);
    }
}
