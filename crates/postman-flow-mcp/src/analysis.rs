//! Read-only authoring. The compiler decides which declarations exist and which
//! names are visible. Walk only expression-bearing source fields to recover the
//! exact use sites erased by lowering (especially API calls and concatenations).
pub(crate) mod budget;
mod disclosure;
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
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};
use types::*;

const MAX_STEPS: usize = 64;
const MAX_EDGES: usize = 128;
const MAX_NAMES: usize = 256;
const MAX_DIAGNOSTICS: usize = 32;

pub(super) fn resolve(
    server: &FlowMcpServer,
    args: ResolveScopeArguments,
) -> Result<ResolveScopeOutput, String> {
    let mut analysis = analyze(server, args.source, Some(&args.field), None)?;
    analysis.protect(server);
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
    let mut report = analyze(server, args.source, None, args.step_id.as_deref())?;
    report.protect(server);
    Ok(report.graph)
}

#[derive(Default)]
struct Report {
    budget: budget::Response,
    graph: ExplainFlowOutput,
    position: Option<Site>,
    candidates: Vec<Candidate>,
    output_count: usize,
    unresolved: Vec<String>,
}

impl Report {
    fn diagnostics(&mut self, mut diagnostics: Vec<FlowDiagnostic>) {
        if diagnostics.len() > MAX_DIAGNOSTICS {
            self.graph.truncated = true;
            diagnostics
                .sort_by_key(|d| matches!(d.code.as_str(), "UnknownInput" | "UnavailableOutput"));
            diagnostics.truncate(MAX_DIAGNOSTICS);
        }
        for mut d in diagnostics {
            if !self.reserve(budget::diagnostic(&d)) {
                // Keep a categorical error even if its source location is too long.
                d.location = multi::FlowDiagnosticLocation {
                    field: "$".into(),
                    ..Default::default()
                };
                if !self.reserve(budget::diagnostic(&d)) {
                    continue;
                }
            }
            self.graph.diagnostics.push(d);
        }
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
    if !budget::fits(&tree) {
        report.graph.truncated = true;
        report.diagnostics(vec![FlowDiagnostic {
            code: "AnalysisLimit".into(),
            location: multi::FlowDiagnosticLocation {
                field: "$".into(),
                file: Some(name),
                ..Default::default()
            },
            message: "Flow exceeds the static analysis work budget".into(),
            hint: "Reduce the document, repeated API templates or argument expressions.".into(),
        }]);
        return Ok(report);
    }
    let position = field
        .map(|s| Position::find(&tree, &source, s))
        .transpose()?;
    let mut info = AuthoringInfo {
        diagnostic_limit: std::num::NonZeroUsize::new(MAX_DIAGNOSTICS + 1),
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
            // Never describe a partial plan as executable. Reference errors
            // still have useful scope, including in an unused API definition.
            if !can_recover {
                return Ok(report);
            }
        }
    }
    let mut view = View {
        source: &source,
        tree: &tree,
        info: &info,
        position,
        focus,
        legacy,
        definition_sensitive: BTreeSet::new(),
        report,
    };
    if !info.steps.is_empty() || !info.inputs.is_empty() || info.visible.is_some() {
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
        let sensitive = std::mem::take(&mut view.definition_sensitive);
        view.api(&api, None, false, &sensitive);
    } else if !legacy && !view.report.graph.valid && view.position.is_none() {
        // V2 validates unused definitions too. Resolve their actual wire
        // fields, including nested expressions and escaped API names.
        if let Some(apis) = tree["apis"].as_object() {
            for api in apis.keys() {
                view.api(api, None, false, &BTreeSet::new());
            }
        }
    }
    // A syntactically invalid legacy expression can stop lowering before
    // the compiler has supplied any scope. Keep its structured diagnostic.
    if view.position.as_ref().is_some_and(|p| !p.matched)
        && (info.visible.is_some() || !info.steps.is_empty() || view.report.graph.valid)
    {
        return Err("expected a reference expression or step insertion position".into());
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
    source: &'a MergedDocument,
    tree: &'a Value,
    info: &'a AuthoringInfo,
    position: Option<Position<'a>>,
    focus: Option<&'a str>,
    legacy: bool,
    // Only used when resolving the selected definition, never for call sites.
    definition_sensitive: BTreeSet<String>,
    report: Report,
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

#[derive(Clone, Copy)]
enum Syntax {
    Expression,
    Condition,
    Calc,
    BodyOutput,
}

impl Candidate {
    fn at_use(&self, syntax: Syntax) -> Self {
        let mut candidate = self.clone();
        match syntax {
            Syntax::Expression => {}
            Syntax::Condition => {
                candidate.reference = json!({"eq":[candidate.reference, {"literal":true}]});
            }
            Syntax::Calc => {
                let name = self.name.replace('\\', "\\\\").replace('`', "\\`");
                candidate.reference = Value::String(format!("`{name}`"));
            }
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
    fn site(&self, field: &str, step_id: Option<&str>) -> Site {
        let location = self.source.field_origin(field);
        Site {
            field: field.to_owned(),
            step_id: step_id.map(str::to_owned),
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
