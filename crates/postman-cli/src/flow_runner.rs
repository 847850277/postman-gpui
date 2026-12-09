use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

use futures::StreamExt;
use postman_flow::{
    execute_flow, kernel,
    multi::{self, CompileOptions, CompiledFlow, MultiEvent, MultiSession},
    FlowInputs, FlowPlan, FlowSessionEnvironment,
};
use postman_http::{request::RequestOptions, HttpTransport};
use serde_json::Value;

use crate::{report::ReportBuilder, LoopProgress, RunReport};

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
    prepare_flow_in_workspace(source, path, None, options)
}

/// An explicit root makes the filesystem entry authoritative: caller-provided
/// source text cannot bypass the shared descriptor-relative entry reader.
pub fn prepare_flow_in_workspace(
    source: &str,
    path: &Path,
    root: Option<&Path>,
    options: &CompileOptions,
) -> Result<CompiledFlow, String> {
    if let Some(root) = root {
        let (workspace, name) = workspace_entry(path, root)?;
        let source = workspace.read_entry(&name)?;
        let doc = multi::parse_document(&source).map_err(|e| format!("{}: {e}", path.display()))?;
        return doc
            .compile_with_resolver(options, &workspace, Some(&name), Default::default())
            .map_err(|e| e.to_string());
    }
    let doc = multi::parse_document(source).map_err(|e| format!("{}: {e}", path.display()))?;
    if !doc.requires_modules() {
        return doc
            .compile(options)
            .map_err(|e| format!("{}: {e}", path.display()));
    }
    let entry = std::path::absolute(path).map_err(|_| "cannot resolve entry path")?;
    let (workspace, name) =
        workspace_entry(&entry, entry.parent().ok_or("entry parent unavailable")?)?;
    doc.compile_with_resolver(options, &workspace, Some(&name), Default::default())
        .map_err(|e| e.to_string())
}

fn workspace_entry(path: &Path, root: &Path) -> Result<(multi::ModuleWorkspace, String), String> {
    let entry = std::path::absolute(path).map_err(|_| "cannot resolve entry path")?;
    let root = std::path::absolute(root).map_err(|_| "cannot resolve workspace root")?;
    let name = entry
        .strip_prefix(&root)
        .ok()
        .and_then(|p| p.to_str())
        .ok_or("entry must be beneath the workspace root")?
        .to_owned();
    Ok((multi::ModuleWorkspace::new(&root)?, name))
}

/// Bounded entry reading for hosts with an explicit workspace root, including
/// legacy .http files. It never canonicalizes or follows the entry path.
pub fn read_source_in_workspace(path: &Path, root: &Path) -> Result<String, String> {
    let (workspace, name) = workspace_entry(path, root)?;
    workspace.read_entry(&name)
}

pub async fn run_compiled_flow<T: HttpTransport>(
    transport: T,
    plan: CompiledFlow,
    variables: &BTreeMap<String, String>,
    mut session: MultiSession,
    mut progress: impl FnMut(LoopProgress<'_>),
) -> Result<RunReport, String> {
    let mut report = ReportBuilder::new(&plan);
    for (name, value) in variables
        .iter()
        .filter(|(name, _)| plan.declares_input(name))
    {
        let json = parse_flow_input_value(value);
        let value = if plan.typed_plan().is_some() {
            multi::input_value(json)?
        } else {
            kernel::FlowValue::from_legacy_json(json)
        };
        session.inputs.insert(name.clone(), value);
    }
    let mut events = multi::execute_document(plan, transport, session)?;
    while let Some(event) = events.next().await {
        match event? {
            MultiEvent::Http(e) => report.record(e, &mut progress),
            MultiEvent::Kernel(e) => report.record_kernel(e, &mut progress),
        }
    }
    let mut report = report.finish();
    report.redact(|name, value| events.is_sensitive_output(name, value));
    Ok(report)
}

pub async fn run_flow_plan<T: HttpTransport>(
    transport: T,
    plan: FlowPlan,
    inputs: FlowInputs,
    options: RequestOptions,
) -> Result<RunReport, String> {
    execute_plan(
        transport,
        plan,
        inputs,
        options,
        ReportBuilder::default(),
        |_| {},
    )
    .await
}

async fn execute_plan<T: HttpTransport>(
    transport: T,
    plan: FlowPlan,
    inputs: FlowInputs,
    options: RequestOptions,
    mut report: ReportBuilder,
    mut progress: impl FnMut(LoopProgress<'_>),
) -> Result<RunReport, String> {
    let declared: HashSet<&str> = plan
        .inputs()
        .iter()
        .map(|input| input.name.as_str())
        .collect();
    let inputs = inputs.declared_only(|name| declared.contains(name));
    let session = FlowSessionEnvironment::new(inputs).with_request_options(options);
    let events = execute_flow(plan, transport, session)
        .map_err(|error| format!("failed to start flow: {error}"))?;
    let mut events = std::pin::pin!(events);

    while let Some(event) = events.next().await {
        report.record(event.map_err(|error| error.to_string())?, &mut progress);
    }
    Ok(report.finish())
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
