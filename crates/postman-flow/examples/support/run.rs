//! Shared runner for standalone HTTP documents. No SQL runtime or profiles needed.
use futures::StreamExt;
use postman_flow::{
    kernel::{self, RunOutcome},
    multi::{self, CompileOptions, CompiledFlow, DomainSet, FlowProblem, MultiEvent, MultiSession},
    FlowEvent,
};
use postman_http::request::RequestOptions;
use postman_request::RequestClient;
use std::collections::BTreeMap;

pub fn compile_http(source: &str) -> Result<CompiledFlow, FlowProblem> {
    multi::compile_flow(
        source,
        &CompileOptions {
            domains: DomainSet::HTTP,
            ..Default::default()
        },
    )
}

pub async fn run_live(
    plan: CompiledFlow,
    inputs: BTreeMap<String, serde_json::Value>,
) -> Result<(), Box<dyn std::error::Error>> {
    let transport =
        RequestClient::try_new(concat!("postman-flow-examples/", env!("CARGO_PKG_VERSION")))?;
    run_with_transport(plan, inputs, transport).await
}

pub async fn run_with_transport(
    plan: CompiledFlow,
    inputs: BTreeMap<String, serde_json::Value>,
    transport: impl postman_http::HttpTransport,
) -> Result<(), Box<dyn std::error::Error>> {
    let session = MultiSession {
        request_options: RequestOptions {
            timeout_ms: Some(15_000),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut events = multi::start_compiled_flow(transport, plan, inputs, session)?;
    let mut success = false;
    while let Some(event) = events.next().await {
        let event = event?;
        println!("{event:?}");
        match event {
            MultiEvent::Kernel(kernel::FlowEvent::FlowFinished { report }) => {
                success = report.outcome == RunOutcome::Succeeded;
            }
            // The versioned runner also accepts legacy HTTP documents.
            MultiEvent::Http(FlowEvent::FlowFinished {
                success: finished, ..
            }) => {
                success = finished;
            }
            _ => {}
        }
    }
    if !success {
        return Err("flow failed, inspect the events above".into());
    }
    Ok(())
}
