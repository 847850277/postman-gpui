use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FlowSummary {
    pub schema_version: u64,
    pub name: String,
    /// Top-level steps. Each loop exposes its ordered children in `steps`.
    pub step_count: usize,
    pub inputs: Vec<InputSummary>,
    pub steps: Vec<StepSummary>,
    pub outputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<StepSummary>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct InputSummary {
    pub name: String,
    pub required: bool,
    pub sensitive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct StepSummary {
    pub id: String,
    pub name: String,
    /// Inline HTTP and API catalog calls are distinguished as `http` and `api`.
    pub request_kind: String,
    pub conditional: bool,
    pub checks: usize,
    pub exports: Vec<String>,
    pub steps: Vec<StepSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<StepSummary>,
}
impl Document {
    pub fn schema_version(&self) -> u64 {
        match self {
            #[cfg(feature = "http")]
            Self::V1(_) => 1,
            Self::V2(_) => 2,
        }
    }
    pub fn summary(&self) -> FlowSummary {
        match self {
            #[cfg(feature = "http")]
            Self::V1(d) => FlowSummary {
                cleanup: vec![],
                schema_version: 1,
                name: d.flow.name.clone(),
                step_count: d.flow.steps.len(),
                inputs: d
                    .flow
                    .inputs
                    .iter()
                    .map(|i| InputSummary {
                        name: i.name.clone(),
                        required: i.default.is_none(),
                        sensitive: i.sensitive,
                    })
                    .collect(),
                steps: d.flow.steps.iter().map(legacy).collect(),
                outputs: d.flow.outputs.iter().map(|o| o.name.clone()).collect(),
            },
            Self::V2(d) => {
                let flow = &d.source.flow;
                FlowSummary {
                    cleanup: flow
                        .finally
                        .as_ref()
                        .map_or_else(Vec::new, |c| c.steps.iter().map(step).collect()),
                    schema_version: 2,
                    name: flow.name.clone(),
                    step_count: flow.steps.len(),
                    inputs: flow
                        .inputs
                        .iter()
                        .map(|i| InputSummary {
                            name: i.name.clone(),
                            required: i.default.is_none(),
                            sensitive: i.sensitive
                                || core::sensitive_name(&i.name)
                                || i.default.as_ref().is_some_and(FlowValue::is_sensitive),
                        })
                        .collect(),
                    steps: flow.steps.iter().map(step).collect(),
                    outputs: flow.outputs.iter().map(|o| o.name.clone()).collect(),
                }
            }
        }
    }
}
fn step(s: &Step) -> StepSummary {
    let mut nested = vec![];
    let (kind, checks, exports) = match &s.action {
        Action::Subflow { resolved, .. } => {
            if let Some(doc) = resolved {
                nested = doc.source.flow.steps.iter().map(step).collect();
                fn qualify(summary: &mut StepSummary, prefix: &str) {
                    summary.id = format!("{prefix}::{}", summary.id);
                    for child in summary.steps.iter_mut().chain(summary.cleanup.iter_mut()) {
                        qualify(child, prefix);
                    }
                }
                for child in &mut nested {
                    qualify(child, &s.id);
                }
            }
            (
                "subflow",
                0,
                resolved.as_ref().map_or_else(Vec::new, |d| {
                    d.source
                        .flow
                        .outputs
                        .iter()
                        .map(|o| o.name.clone())
                        .collect()
                }),
            )
        }
        Action::Assert { .. } => ("assert", 1, vec![]),
        Action::Group { steps, exports } => {
            nested = steps.iter().map(step).collect();
            ("group", 0, exports.iter().map(|e| e.name.clone()).collect())
        }
        #[cfg(feature = "http")]
        Action::Http(h) => h.inspection(),
        #[cfg(feature = "sql")]
        Action::Sql(q) => {
            let (checks, exports) = q.inspection();
            ("sql", checks, exports)
        }
        #[cfg(feature = "sql")]
        Action::SqlTransaction(_) => ("sql_transaction", 0, vec![]),
        Action::IterationOutcome {} => (
            "iteration_outcome",
            0,
            super::super::outcome::OUTPUTS.map(String::from).to_vec(),
        ),
        Action::ForEach { fields, steps } => {
            nested = steps.iter().map(step).collect();
            (
                "for_each",
                0,
                fields.exports.iter().map(|e| e.name.clone()).collect(),
            )
        }
        Action::RepeatUntil { fields, steps } => {
            nested = steps.iter().map(step).collect();
            (
                "repeat_until",
                0,
                fields.carry.iter().map(|e| e.name.clone()).collect(),
            )
        }
    };
    StepSummary {
        cleanup: s
            .finally
            .as_ref()
            .map_or_else(Vec::new, |c| c.steps.iter().map(step).collect()),
        id: s.id.clone(),
        name: s.name.as_ref().unwrap_or(&s.id).clone(),
        request_kind: kind.into(),
        conditional: s.when.is_some() || s.precondition.is_some(),
        checks,
        exports,
        steps: nested,
    }
}
#[cfg(feature = "http")]
fn legacy(s: &http_flow::HttpStepDefinition) -> StepSummary {
    use http_flow::HttpRequestSource::*;
    let kind = match &s.request {
        Inline(_) => "http",
        Api(_) => "api",
        ForEach(_) => "for_each",
        RepeatUntil(_) => "repeat_until",
    };
    let (steps, exports) = match &s.request {
        ForEach(l) => (
            l.steps.iter().map(legacy).collect(),
            l.collect.iter().map(|e| e.name.clone()).collect(),
        ),
        RepeatUntil(l) => (
            l.steps.iter().map(legacy).collect(),
            l.carry.iter().map(|e| e.name.clone()).collect(),
        ),
        _ => (vec![], s.exports.iter().map(|e| e.name.clone()).collect()),
    };
    StepSummary {
        cleanup: vec![],
        id: s.id.clone(),
        name: s.name.clone(),
        request_kind: kind.into(),
        conditional: s.when.is_some(),
        checks: s.checks.len(),
        exports,
        steps,
    }
}
