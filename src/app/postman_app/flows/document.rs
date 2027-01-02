//! Authoring keeps source distinct from the HTTP form projection. Compilation and
//! persistence always consume the complete source, never the editable subset.
mod http;
mod inputs;
#[cfg(test)]
mod review_tests;
mod syntax;
#[cfg(test)]
mod tests;

use super::model::{request_summary, StepEdit};
use crate::models::HttpMethod;
use postman_flow::{multi, FlowDefinition, FlowDocument, FlowInputSpec};
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Snapshot {
    Legacy(FlowDocument),
    /// Every field in this definition is authored by the inline HTTP editor.
    HttpV2(FlowDefinition),
    /// The projection can omit entire steps. Only source patches may change it.
    Source {
        http: FlowDefinition,
        raw: Box<RawDocument>,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RawDocument {
    source: String,
    root: syntax::Node,
    version: u64,
    includes: bool,
    rows: Vec<StepRow>,
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct StepRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub method: Option<HttpMethod>,
    pub description: String,
    pub conditional: bool,
    pub checks: usize,
    pub exports: Vec<String>,
}
impl From<FlowDocument> for Snapshot {
    fn from(http: FlowDocument) -> Self {
        Self::Legacy(http)
    }
}
impl Snapshot {
    pub fn flow(&self) -> &FlowDefinition {
        match self {
            Self::Legacy(doc) => &doc.flow,
            Self::HttpV2(flow) | Self::Source { http: flow, .. } => flow,
        }
    }
    pub fn editable_flow(&mut self) -> Option<&mut FlowDefinition> {
        match self {
            Self::Legacy(doc) => Some(&mut doc.flow),
            Self::HttpV2(flow) => Some(flow),
            Self::Source { .. } => None,
        }
    }
    fn raw(&self) -> Option<&RawDocument> {
        match self {
            Self::Source { raw, .. } => Some(raw),
            _ => None,
        }
    }
    pub fn parse(source: &str) -> Result<Self, String> {
        let root = match syntax::parse(source) {
            Ok(root) => root,
            // Retain the legacy codec's detailed syntax errors and support for
            // files the source range parser cannot represent.
            Err(error) => {
                return postman_flow::parse_flow_yaml(source)
                    .map(Into::into)
                    .map_err(|detail| format!("{error} · {detail}"))
            }
        };
        let version = root
            .get("schema_version")
            .and_then(|n| yaml_serde::from_str::<u64>(&excerpt(source, n.resolved())).ok())
            .ok_or("Flow YAML needs schema_version 1 or 2.")?;
        if !matches!(version, 1 | 2) {
            return Err("Flow YAML needs schema_version 1 or 2.".into());
        }
        let flow = root.get("flow").ok_or("Flow YAML needs a flow mapping.")?;
        let steps = flow.get("steps");
        let includes = root.get("includes").is_some() || steps.is_some_and(has_includes);
        if version == 1 {
            match postman_flow::parse_flow_yaml(source) {
                Ok(document) => return Ok(document.into()),
                Err(_) if includes || steps.is_some_and(unknown_legacy_step) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        if steps.is_none() && !includes {
            return Err("Flow YAML needs flow.steps.".into());
        }
        if steps.is_some_and(|s| !s.is_sequence()) {
            return Err("flow.steps must be a sequence.".into());
        }
        let decoded: Option<Value> = yaml_serde::from_str(source).ok();
        let mut http = FlowDefinition::new(flow.field("name"));
        if let Some(inputs) = flow.get("inputs") {
            for (index, input) in inputs.items().iter().enumerate() {
                let value = decoded
                    .as_ref()
                    .and_then(|d| d.get("flow")?.get("inputs")?.get(index));
                let name = input.field("name").to_owned();
                let default = value.and_then(|v| v.get("default")).cloned().or_else(|| {
                    input
                        .get("default")
                        .and_then(|n| yaml_serde::from_str(&excerpt(source, n.resolved())).ok())
                });
                let declared_sensitive = value
                    .and_then(|v| v.get("sensitive"))
                    .and_then(Value::as_bool)
                    .or_else(|| {
                        input.get("sensitive").and_then(|n| {
                            yaml_serde::from_str::<bool>(&excerpt(source, n.resolved())).ok()
                        })
                    })
                    .unwrap_or(false);
                let mut spec = FlowInputSpec {
                    name,
                    default,
                    sensitive: declared_sensitive,
                };
                if version == 2 {
                    spec.sensitive = v2_sensitive(&spec);
                }
                http.inputs.push(spec);
            }
        }
        // Reserve source IDs before allocating row identities for incomplete or
        // duplicate steps, so a synthetic row can never redirect an HTTP edit.
        let items = steps.map_or(&[][..], syntax::Node::items);
        let mut reserved: std::collections::HashSet<_> =
            items.iter().map(|n| n.field("id").to_owned()).collect();
        let mut ids = std::collections::HashSet::new();
        let mut rows = Vec::new();
        for (ix, node) in items.iter().enumerate() {
            let source_id = node.field("id");
            let id = if !source_id.is_empty() && ids.insert(source_id.to_owned()) {
                source_id.to_owned()
            } else {
                let mut candidate = format!("__studio_step_{ix}");
                while !reserved.insert(candidate.clone()) {
                    candidate.push('_');
                }
                candidate
            };
            let kind = if version == 2 {
                node.field("kind")
            } else {
                node.get("request").map_or("", |n| n.field("kind"))
            };
            let projected = (!includes
                && !root.is_shared()
                && !flow.is_shared()
                && !steps.is_some_and(syntax::Node::is_shared)
                && !node.has_anchor())
            .then(|| http::project(&excerpt(source, node), version))
            .flatten()
            .filter(|s| s.id == id);
            let (method, description) =
                projected.as_ref().map(request_summary).unwrap_or_else(|| {
                    (
                        None,
                        if includes {
                            "File includes · Readonly YAML · Check/Run with CLI or MCP".into()
                        } else {
                            match kind {
                                "sql" | "sql_transaction" => {
                                    format!(
                                        "{} · Readonly YAML",
                                        kind.replace('_', " ").to_uppercase()
                                    )
                                }
                                "http" | "api" | "for_each" | "repeat_until"
                                | "iteration_outcome" => {
                                    format!("{} · Readonly YAML", kind.replace('_', " "))
                                }
                                _ => format!("Unknown kind: {kind} · Check and Run blocked"),
                            }
                        },
                    )
                });
            rows.push(StepRow {
                id,
                name: node.field("name").into(),
                kind: kind.into(),
                method,
                description,
                conditional: node.get("when").is_some(),
                checks: node
                    .get("checks")
                    .or_else(|| node.get("assertions"))
                    .map_or(0, |n| n.items().len()),
                exports: node
                    .get(if version == 2 && kind == "repeat_until" {
                        "carry"
                    } else {
                        "exports"
                    })
                    .map_or_else(Vec::new, |n| match &n.resolved().kind {
                        syntax::Kind::Map(v, _) => v
                            .iter()
                            .filter_map(|(k, _)| k.text().map(str::to_owned))
                            .collect(),
                        _ => n.items().iter().map(|n| n.field("name").into()).collect(),
                    }),
            });
            if let Some(step) = projected {
                http.steps.push(step);
            }
        }
        // Reopen our own drafts with structural editing only when the entire
        // document is reproducible, including formatting and all top-level keys.
        if version == 2
            && !includes
            && http.steps.len() == items.len()
            && !root.has_anchor()
            && http::yaml(&http).is_ok_and(|yaml| yaml == source)
        {
            return Ok(Self::HttpV2(http));
        }
        Ok(Self::Source {
            http,
            raw: Box::new(RawDocument {
                source: source.into(),
                root,
                version,
                includes,
                rows,
            }),
        })
    }
    pub fn is_raw(&self) -> bool {
        matches!(self, Self::Source { .. })
    }
    pub fn version(&self) -> u64 {
        match self {
            Self::Legacy(_) => 1,
            Self::HttpV2(_) => 2,
            Self::Source { raw, .. } => raw.version,
        }
    }
    pub fn yaml(&self) -> Result<String, String> {
        match self {
            Self::Legacy(doc) => {
                postman_flow::write_flow_yaml(doc).map_err(|e| format!("{:?} · {e}", e.code))
            }
            Self::HttpV2(flow) => {
                let source = http::yaml(flow)?;
                // Enforce the same byte and nesting limits as Open, independently of Check.
                syntax::parse(&source)?;
                Ok(source)
            }
            Self::Source { raw, .. } => Ok(raw.source.clone()),
        }
    }
    fn document(&self) -> Result<multi::Document, multi::FlowProblem> {
        match self {
            Self::Legacy(doc) => Ok(multi::Document::V1(doc.clone())),
            Self::HttpV2(flow) => {
                let source = http::yaml(flow).map_err(|message| multi::FlowDiagnostic {
                    code: "Serialization".into(),
                    location: multi::FlowDiagnosticLocation {
                        field: "flow".into(),
                        ..Default::default()
                    },
                    message,
                    hint: "Check the HTTP fields.".into(),
                })?;
                multi::parse_document(&source)
            }
            Self::Source { raw, .. } => {
                check_includes(raw.includes)?;
                multi::parse_document(&raw.source)
            }
        }
    }
    pub fn compile(
        &self,
        options: &multi::CompileOptions,
    ) -> Result<multi::CompiledFlow, multi::FlowProblem> {
        self.document()?.compile(options)
    }
    pub fn summary(&self) -> Result<multi::FlowSummary, multi::FlowProblem> {
        Ok(self.document()?.summary())
    }
    pub fn rows(&self) -> Vec<StepRow> {
        if let Some(raw) = self.raw() {
            return raw.rows.clone();
        }
        self.flow()
            .steps
            .iter()
            .map(|step| {
                let (method, description) = request_summary(step);
                StepRow {
                    id: step.id.clone(),
                    name: step.name.clone(),
                    kind: "http".into(),
                    method,
                    description,
                    conditional: step.when.is_some(),
                    checks: step.checks.len(),
                    exports: step.exports.iter().map(|e| e.name.clone()).collect(),
                }
            })
            .collect()
    }
    pub fn output_count(&self) -> usize {
        self.raw().map_or(self.flow().outputs.len(), |r| {
            r.root
                .get("flow")
                .and_then(|n| n.get("outputs"))
                .map_or(0, |n| n.items().len())
        })
    }
    pub fn variables(&self, step_id: &str) -> Vec<String> {
        if !self.is_raw() {
            return super::request_source::variables(self.flow(), step_id);
        }
        let mut names: Vec<_> = self
            .flow()
            .inputs
            .iter()
            .map(|i| format!("inputs.{}", i.name))
            .collect();
        for step in self.rows().iter().take_while(|s| s.id != step_id) {
            names.extend(
                step.exports
                    .iter()
                    .map(|name| format!("steps.{}.{name}", step.id)),
            );
        }
        names
    }
    pub fn step_yaml(&self, id: &str) -> Option<String> {
        let raw = self.raw()?;
        let ix = raw.rows.iter().position(|r| r.id == id)?;
        let node = raw.root.get("flow")?.get("steps")?.items().get(ix)?;
        // Keep indentation meaningful in the readonly excerpt.
        Some(excerpt(&raw.source, node.resolved()))
    }
    pub fn rename(&mut self, name: String) -> Result<(), String> {
        if self.flow().name == name {
            return Ok(());
        }
        if let Some(flow) = self.editable_flow() {
            flow.name = name;
            return Ok(());
        }
        let raw = self.raw().unwrap();
        let source =
            raw.root
                .get("flow")
                .unwrap()
                .replace(&raw.source, "name", Some(&json!(name)))?;
        *self = Self::parse(&source)?;
        Ok(())
    }
    pub fn set_inputs(&mut self, inputs: &[FlowInputSpec]) -> Result<(), String> {
        if self.flow().inputs == inputs {
            return Ok(());
        }
        match self {
            Self::Legacy(doc) => doc.flow.inputs = inputs.to_vec(),
            Self::HttpV2(flow) => {
                flow.inputs = inputs.to_vec();
                for input in &mut flow.inputs {
                    input.sensitive = v2_sensitive(input);
                }
            }
            Self::Source { http, raw } => {
                let source = inputs::patch(&raw.source, &http.inputs, inputs)?;
                *self = Self::parse(&source)?;
            }
        }
        Ok(())
    }
    pub fn edit_raw(&mut self, id: &str, edit: &StepEdit) -> Result<(), String> {
        let raw = self.raw().ok_or("Not a source document.")?;
        if !self.flow().steps.iter().any(|step| step.id == id) {
            return Err("Edit this readonly step in the source YAML file.".into());
        }
        let ix = raw
            .rows
            .iter()
            .position(|r| r.id == id)
            .ok_or("Step no longer exists.")?;
        let node = &raw.root.get("flow").unwrap().get("steps").unwrap().items()[ix];
        let Some((field, value)) = http::edit(edit)? else {
            return Ok(());
        };
        let owner = if raw.version == 1 && matches!(field, "method" | "url" | "headers" | "body") {
            node.get("request").ok_or("Step has no HTTP request.")?
        } else {
            node
        };
        let source = owner.replace(&raw.source, field, value.as_ref())?;
        *self = Self::parse(&source)?;
        Ok(())
    }
}

/// Match the kernel even while other unfinished fields prevent compilation.
pub(super) fn v2_sensitive(spec: &FlowInputSpec) -> bool {
    spec.sensitive
        || postman_flow::kernel::sensitive_name(&spec.name)
        || spec
            .default
            .as_ref()
            .and_then(|v| multi::input_value(v.clone()).ok())
            .is_some_and(|v| v.is_sensitive())
}

fn excerpt(source: &str, node: &syntax::Node) -> String {
    let start = node.range.start;
    let line = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = source[line..start].chars().count();
    let text = &source[node.range.clone()];
    let mut lines = text.split_inclusive('\n');
    let mut result = lines.next().unwrap_or_default().to_owned();
    for line in lines {
        result.push_str(line.strip_prefix(&" ".repeat(indent)).unwrap_or(line));
    }
    result
}

fn check_includes(includes: bool) -> Result<(), multi::FlowProblem> {
    if includes {
        return Err(multi::FlowDiagnostic {
            code: "FileIncludes".into(),
            location: multi::FlowDiagnosticLocation { field: "includes".into(), ..Default::default() },
            message: "File includes are preserved as source YAML".into(),
            hint: "Check or run this file with postman-g --root or MCP; desktop does not resolve files.".into(),
        }.into());
    }
    Ok(())
}

fn has_includes(steps: &syntax::Node) -> bool {
    let mut pending: Vec<_> = steps.items().iter().collect();
    let mut visited = std::collections::HashSet::new();
    while let Some(node) = pending.pop() {
        let node = node.resolved();
        if !visited.insert((node.range.start, node.range.end)) {
            continue;
        }
        if node.get("include").is_some() {
            return true;
        }
        if let Some(steps) = node.get("steps") {
            pending.extend(steps.items());
        }
    }
    false
}

fn unknown_legacy_step(steps: &syntax::Node) -> bool {
    let mut pending: Vec<_> = steps.items().iter().collect();
    let mut visited = std::collections::HashSet::new();
    while let Some(node) = pending.pop() {
        let node = node.resolved();
        if !visited.insert((node.range.start, node.range.end)) {
            continue;
        }
        let kind = node
            .get("request")
            .map_or_else(|| node.field("kind"), |n| n.field("kind"));
        if !kind.is_empty() && !matches!(kind, "http" | "api" | "for_each" | "repeat_until") {
            return true;
        }
        if let Some(steps) = node.get("steps") {
            pending.extend(steps.items());
        }
    }
    false
}
