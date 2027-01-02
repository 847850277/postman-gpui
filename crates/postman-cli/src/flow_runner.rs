use std::{collections::BTreeMap, path::Path};

use futures::StreamExt;
use postman_flow::{
    kernel::FlowInputs,
    multi::{
        compile_flow, start_compiled_flow, CompileOptions, CompiledFlow, MultiEvent, MultiSession,
    },
    sql::SqlRuntime,
};
use postman_http::{request::RequestOptions, HttpTransport};
use serde_json::Value;

use crate::{report::ReportBuilder, FileKind, LoopProgress, RunReport};

#[derive(Debug, Clone)]
pub struct FlowCheckReport {
    pub name: String,
    pub step_count: usize,
}

pub fn check_flow(source: &str, path: &Path) -> Result<FlowCheckReport, String> {
    let plan = prepare_flow(source, path, &CompileOptions::default())?;
    Ok(FlowCheckReport {
        name: plan.name().to_string(),
        step_count: plan.step_count(),
    })
}

pub async fn run_flow<T: HttpTransport>(
    transport: T,
    path: &Path,
    source: &str,
    variables: &BTreeMap<String, String>,
    options: RequestOptions,
) -> Result<RunReport, String> {
    run_flow_with_progress(transport, path, source, variables, options, |_| {}).await
}

/// Run a native flow and observe loop progress without changing the JSON report.
pub async fn run_flow_with_progress<T: HttpTransport>(
    transport: T,
    path: &Path,
    source: &str,
    variables: &BTreeMap<String, String>,
    options: RequestOptions,
    progress: impl FnMut(LoopProgress<'_>),
) -> Result<RunReport, String> {
    let plan = prepare_flow(source, path, &CompileOptions::default())?;
    run_compiled_flow(
        transport,
        plan,
        variables,
        MultiSession {
            request_options: options,
            ..Default::default()
        },
        progress,
    )
    .await
    .map_err(|error| format!("{}: {error}", path.display()))
}

pub fn prepare_flow(
    source: &str,
    path: &Path,
    options: &CompileOptions,
) -> Result<CompiledFlow, String> {
    compile_flow(source, options).map_err(|e| format!("{}: {e}", path.display()))
}

pub async fn run_compiled_flow<T: HttpTransport>(
    transport: T,
    plan: CompiledFlow,
    variables: &BTreeMap<String, String>,
    session: MultiSession,
    progress: impl FnMut(LoopProgress<'_>),
) -> Result<RunReport, String> {
    let inputs = variables
        .iter()
        .map(|(name, value)| (name.clone(), parse_flow_input_value(value)));
    run_with_inputs(transport, plan, inputs, session, FileKind::Flow, progress).await
}

async fn run_with_inputs<T: HttpTransport>(
    transport: T,
    plan: CompiledFlow,
    inputs: impl IntoIterator<Item = (String, Value)>,
    session: MultiSession,
    kind: FileKind,
    mut progress: impl FnMut(LoopProgress<'_>),
) -> Result<RunReport, String> {
    let mut report = ReportBuilder::new(&plan, session.sql.clone());
    let mut events = start_compiled_flow(transport, plan, inputs, session)?;
    while let Some(event) = events.next().await {
        match event? {
            MultiEvent::Http(e) => report.record_http(e),
            MultiEvent::Kernel(e) => report.record_kernel(e, kind, &events, &mut progress),
        }
    }
    Ok(report.finish(&events))
}

pub async fn run_flow_plan<T: HttpTransport>(
    transport: T,
    plan: CompiledFlow,
    inputs: FlowInputs,
    options: RequestOptions,
) -> Result<RunReport, String> {
    run_flow_plan_with_datasources(transport, plan, inputs, options, None).await
}

/// Plain HTTP files in a mixed suite share the host's credential redaction.
pub async fn run_flow_plan_with_datasources<T: HttpTransport>(
    transport: T,
    plan: CompiledFlow,
    inputs: FlowInputs,
    options: RequestOptions,
    sql: Option<SqlRuntime>,
) -> Result<RunReport, String> {
    // Plain .http overrides are literal strings, even when they look like JSON.
    let session = MultiSession {
        inputs: inputs
            .into_iter()
            .filter(|(name, _)| plan.declares_input(name))
            .collect(),
        request_options: options,
        sql,
        ..Default::default()
    };
    run_with_inputs(transport, plan, [], session, FileKind::Http, |_| {}).await
}

/// CLI `--input` keeps explicit JSON types, but does not coerce `00123` into `123`.
pub(crate) fn parse_flow_input_value(value: &str) -> Value {
    serde_json::from_str::<Value>(value).unwrap_or_else(|_| Value::String(value.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::parse_flow_input_value;
    use serde_json::json;

    #[test]
    fn flow_inputs_keep_json_types_without_eating_leading_zeros() {
        assert_eq!(parse_flow_input_value("100"), json!(100));
        assert_eq!(parse_flow_input_value("1.5"), json!(1.5));
        assert_eq!(parse_flow_input_value("1e3"), json!(1000.0));
        assert_eq!(parse_flow_input_value("-42.5"), json!(-42.5));
        assert_eq!(parse_flow_input_value("true"), json!(true));
        assert_eq!(parse_flow_input_value("null"), json!(null));
        assert_eq!(parse_flow_input_value(r#""00123""#), json!("00123"));
        assert_eq!(parse_flow_input_value("00123"), json!("00123"));
        assert_eq!(
            parse_flow_input_value("https://example.com"),
            json!("https://example.com")
        );
    }
}
