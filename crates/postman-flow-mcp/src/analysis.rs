//! Read-only authoring. The compiler decides which declarations exist and which
//! names are visible. Walk only expression-bearing source fields to recover the
//! exact use sites erased by lowering (especially API calls and concatenations).
mod expressions;
mod position;
mod steps;
pub(crate) mod types;

use crate::{multi, FlowDiagnostic, FlowMcpServer, FlowSource};
use position::Position;
use postman_flow::{
    files::MergedDocument,
    kernel::{self, authoring::AuthoringInfo, field_path},
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, rc::Rc};
use types::*;

const MAX_STEPS: usize = 64;
const MAX_EDGES: usize = 128;
const MAX_NAMES: usize = 256;
const MAX_DIAGNOSTICS: usize = 32;

pub(super) fn resolve(
    server: &FlowMcpServer,
    args: ResolveScopeArguments,
) -> Result<ResolveScopeOutput, String> {
    let analysis = analyze(server, args.source, Some(&args.field), None)?;
    Ok(ResolveScopeOutput {
        valid: analysis.graph.valid,
        position: analysis.position,
        candidates: analysis.candidates,
        diagnostics: analysis.graph.diagnostics,
        truncated: analysis.graph.truncated,
    })
}

pub(super) fn explain(
    server: &FlowMcpServer,
    args: ExplainFlowArguments,
) -> Result<ExplainFlowOutput, String> {
    Ok(analyze(server, args.source, None, args.step_id.as_deref())?.graph)
}

#[derive(Default)]
struct Report {
    graph: ExplainFlowOutput,
    position: Option<Site>,
    candidates: Vec<Candidate>,
    output_count: usize,
    unresolved: Vec<String>,
}

impl Report {
    fn diagnostics(&mut self, mut diagnostics: Vec<FlowDiagnostic>) {
        self.graph.truncated |= diagnostics.len() > MAX_DIAGNOSTICS;
        diagnostics.truncate(MAX_DIAGNOSTICS);
        self.graph.diagnostics = diagnostics;
    }
}

fn analyze(
    server: &FlowMcpServer,
    source: FlowSource,
    field: Option<&str>,
    focus: Option<&str>,
) -> Result<Report, String> {
    let (yaml, name) = server.source(source)?;
    let mut report = Report::default();
    let source = match server.workspace.loader.merge(&yaml, &name) {
        Ok(source) => source,
        Err(problem) => {
            report.diagnostics(problem.diagnostics());
            return Ok(report);
        }
    };
    let (doc, tree) = match multi::parse_for_authoring(&source.yaml) {
        Ok(parsed) => parsed,
        Err(problem) => {
            report.diagnostics(source.diagnostics(&problem));
            return Ok(report);
        }
    };
    let position = field
        .map(|s| Position::find(&tree, &source, s))
        .transpose()?;
    let mut info = AuthoringInfo {
        position: position.as_ref().and_then(|p| p.slot.clone()),
        ..Default::default()
    };
    let legacy = doc.schema_version() == 1;
    match doc.compile_with_info(&server.options, Some(&mut info)) {
        Ok(plan) => {
            if focus.is_some_and(|id| !plan.steps().contains_key(id)) {
                return Err("unknown step_id in the expanded flow".into());
            }
            report.graph.valid = true;
        }
        Err(problem) => {
            let diagnostics = source.diagnostics(&problem);
            let can_recover = diagnostics.iter().all(|d| {
                matches!(
                    d.code.as_str(),
                    "UnknownInput" | "UnavailableOutput" | "InvalidExpression" | "EmptyFlow"
                )
            });
            report.diagnostics(diagnostics);
            let fields = &mut report.graph.scope_fields;
            for d in problem.diagnostics().into_iter().take(MAX_DIAGNOSTICS) {
                if matches!(
                    d.code.as_str(),
                    "UnknownInput" | "UnavailableOutput" | "InvalidExpression"
                ) && !fields.contains(&d.location.field)
                    && Position::find(&tree, &source, &d.location.field).is_ok()
                {
                    fields.push(d.location.field);
                }
            }
            if !fields.is_empty() {
                report.graph.next_tool = Some("resolve_scope");
            }
            // Never describe a partial plan as executable. Reference errors
            // still have useful scope, including in an unused API definition.
            if !can_recover {
                return Ok(report);
            }
            if field.is_none() && info.steps.is_empty() {
                return Ok(report);
            }
        }
    }
    let mut view = View {
        server,
        source: &source,
        tree: &tree,
        info: &info,
        position,
        focus,
        legacy,
        sensitive_params: Default::default(),
        report,
    };
    if !info.steps.is_empty() || info.visible.is_some() {
        let mut frame = view.builtins();
        for (i, (name, sensitive)) in info.inputs.iter().enumerate() {
            let site = view.site(&format!("flow.inputs[{i}]"), None);
            frame.bind(name, "input", site, *sensitive, "unknown");
        }
        view.steps(
            &tree["flow"]["steps"],
            "flow.steps",
            &mut frame,
            &mut Vec::new(),
        );
        view.capture("flow.outputs", &frame, None);
        for (i, output) in array(&tree["flow"]["outputs"]).iter().enumerate() {
            view.expr(
                &output["value"],
                &format!("flow.outputs[{i}].value"),
                &mut frame,
                None,
                false,
            );
        }
    }
    if let Some(api) = view.position.as_ref().and_then(|p| p.api.clone()) {
        view.api(&api, None, false);
    }
    // A lowered field can cover many uses (e.g. v1 text parts, API bindings
    // or nested map expressions). Prefer the precise wire fields for repair.
    if !view.report.unresolved.is_empty() {
        view.report.graph.scope_fields = std::mem::take(&mut view.report.unresolved);
        view.report.graph.next_tool = Some("resolve_scope");
    }
    Ok(view.report)
}

struct View<'a> {
    server: &'a FlowMcpServer,
    source: &'a MergedDocument,
    tree: &'a Value,
    info: &'a AuthoringInfo,
    position: Option<Position<'a>>,
    focus: Option<&'a str>,
    legacy: bool,
    sensitive_params: std::collections::BTreeSet<(String, String)>,
    report: Report,
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.$".contains(&c))
}

#[derive(Clone, Copy)]
enum Syntax {
    Expression,
    Calc,
    BodyOutput,
}

impl Candidate {
    fn at_use(&self, syntax: Syntax) -> Self {
        let mut candidate = self.clone();
        match syntax {
            Syntax::Expression => {}
            Syntax::Calc => candidate.reference = Value::String(format!("`{}`", self.name)),
            Syntax::BodyOutput => {
                // The v1 output wrapper and the v2 shorthand both lower to a
                // bare step/name pair in collect and carry.from.
                let output = &self.reference["output"];
                candidate.reference = if output.is_object() {
                    output.clone()
                } else {
                    json!({"step": self.reference["step"], "name": output})
                };
            }
        }
        candidate
    }
}

type Outputs = BTreeMap<(String, String), Rc<Candidate>>;

#[derive(Default, Clone)]
struct Frame {
    inputs: BTreeMap<String, Rc<Candidate>>,
    outputs: Outputs,
}

impl Frame {
    fn bind(
        &mut self,
        name: &str,
        kind: &'static str,
        origin: Site,
        sensitive: bool,
        value_type: &'static str,
    ) -> Option<Rc<Candidate>> {
        if !identifier(name) {
            return None;
        }
        self.inputs.insert(
            name.into(),
            Rc::new(Candidate {
                name: name.into(),
                kind,
                origin,
                value_type,
                reference: json!({"input": name}),
                sensitive: sensitive || kernel::sensitive_name(name),
                conditional: false,
            }),
        )
    }
}

impl View<'_> {
    fn safe_name(&self, name: &str) -> bool {
        identifier(name)
            && !self
                .server
                .policy
                .as_ref()
                .is_some_and(|p| p.secrets.is_sensitive("", &Value::from(name)))
    }

    fn site(&self, field: &str, step_id: Option<&str>) -> Site {
        let location = self.source.field_origin(field);
        Site {
            field: multi::safe_field_path(field),
            step_id: step_id.filter(|s| self.safe_name(s)).map(str::to_owned),
            file: location.map(|(f, _)| f.to_owned()),
            source_field: location.map(|(_, p)| p.to_owned()),
        }
    }

    fn builtins(&self) -> Frame {
        let mut frame = Frame::default();
        for key in kernel::BUILTIN_VARIABLES {
            let value_type = match key {
                "$uuid" | "$guid" => "string",
                _ => "integer",
            };
            frame.bind(key, "builtin", self.site("$", None), false, value_type);
        }
        frame
    }
}
