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

    #[tokio::test]
    async fn httpbingo_examples_execute_offline_with_default_inputs() {
        for (scenario, count) in [
            ("minimal", 2),
            ("order_chain", 3),
            ("multi_hop", 5),
            ("dynamic_chain", 8),
            ("json_values", 2),
            ("catalog", 2),
            ("loops", 3),
            ("branching", 3),
        ] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("examples/flows/httpbingo_{scenario}.http.yml"));
            let plan = runner::compile_http(&std::fs::read_to_string(path).unwrap()).unwrap();
            let transport = HttpBingoFixture::default();
            runner::run_with_transport(plan, Default::default(), transport.clone())
                .await
                .unwrap_or_else(|e| panic!("{scenario}: {e}"));
            let requests = transport.requests();
            assert_eq!(requests.len(), count, "{scenario}");
            if scenario == "json_values" {
                let sent = body(&requests[0]);
                assert_eq!(sent["decimal"], "19.95");
                assert_eq!(sent["integer"], 42);
                assert_eq!(sent["numeric_string"], "00123");
                assert_eq!(body(&requests[1])["fields"], sent);
            }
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
