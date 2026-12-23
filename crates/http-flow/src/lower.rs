//! Lower validated v1 source into kernel contracts. No expression evaluation or scheduling here.
use crate::{plan::*, *};
use common_flow as core;
use std::{collections::BTreeMap, sync::Arc};

pub(crate) fn compile(
    name: &str,
    inputs: &[FlowInputSpec],
    steps: &[HttpStepPlan],
    outputs: &[FlowOutputSpec],
    info: Option<&mut core::authoring::AuthoringInfo>,
) -> Result<core::FlowPlan, Vec<Diagnostic>> {
    let definition = core::FlowDefinition {
        name: name.into(),
        inputs: inputs
            .iter()
            .map(|v| core::FlowInputSpec {
                name: v.name.clone(),
                default: v.default.clone().map(core::FlowValue::from_legacy_json),
                sensitive: v.sensitive,
            })
            .collect(),
        steps: steps.iter().map(step).collect(),
        outputs: outputs
            .iter()
            .map(|v| core::FlowOutputSpec {
                name: v.name.clone(),
                value: reference(&v.value),
            })
            .collect(),
    };
    let env = core::CompileEnvironment::default();
    match info {
        Some(info) => core::compile_for_authoring(&definition, &env, true, info),
        None => core::compile_legacy_flow(&definition, &env),
    }
    .map_err(|errors| {
        errors
            .into_iter()
            .map(|error| Diagnostic {
                code: match error.code {
                    core::DiagnosticCode::InvalidName => DiagnosticCode::InvalidName,
                    core::DiagnosticCode::DuplicateName => DiagnosticCode::DuplicateName,
                    core::DiagnosticCode::EmptyFlow => DiagnosticCode::EmptyFlow,
                    core::DiagnosticCode::StepLimitExceeded => DiagnosticCode::StepLimitExceeded,
                    core::DiagnosticCode::UnknownInput => DiagnosticCode::UnknownInput,
                    core::DiagnosticCode::UnavailableOutput => DiagnosticCode::UnavailableOutput,
                    core::DiagnosticCode::ExpressionTooDeep => DiagnosticCode::ExpressionTooDeep,
                    _ => DiagnosticCode::InvalidExpression,
                },
                location: DiagnosticLocation {
                    field: error.location.field,
                    step_id: error.location.step_id,
                    api_id: None,
                },
                message: error.message,
            })
            .collect()
    })
}
fn step(s: &HttpStepPlan) -> core::StepDefinition {
    core::StepDefinition {
        id: s.id.clone(),
        name: s.name.clone(),
        when: s.when.as_ref().map(condition),
        action: match &s.action {
            CompiledStepAction::Http {
                request,
                checks,
                exports,
            } => core::StepAction::Domain(Arc::new(HttpDomain {
                id: s.id.clone(),
                request: request.clone(),
                checks: checks.clone(),
                exports: exports.clone(),
            })),
            CompiledStepAction::ForEach(l) => core::StepAction::ForEach(core::ForEachDefinition {
                items: json(&l.items),
                item_name: l.item_name.clone(),
                index_name: l.index_name.clone(),
                max_iterations: l.max_iterations,
                on_error: match l.on_error {
                    LoopErrorPolicy::FailFast => core::LoopErrorPolicy::FailFast,
                    LoopErrorPolicy::Continue => core::LoopErrorPolicy::Continue,
                },
                steps: l.steps.iter().map(step).collect(),
                collect: l
                    .collect
                    .iter()
                    .map(|c| core::LoopCollection {
                        name: c.name.clone(),
                        step_id: c.step_id.clone(),
                        output: c.output.clone(),
                    })
                    .collect(),
            }),
            CompiledStepAction::RepeatUntil(l) => {
                core::StepAction::RepeatUntil(core::RepeatUntilDefinition {
                    max_iterations: l.max_iterations,
                    interval_ms: l.interval_ms,
                    timeout_ms: l.timeout_ms,
                    until: condition(&l.until),
                    fail_when: l.fail_when.as_ref().map(condition),
                    steps: l.steps.iter().map(step).collect(),
                    carry: l
                        .carry
                        .iter()
                        .map(|c| core::LoopCarry {
                            name: c.name.clone(),
                            initial: json(&c.initial),
                            step_id: c.step_id.clone(),
                            output: c.output.clone(),
                        })
                        .collect(),
                })
            }
        },
    }
}
fn reference(v: &ValueReference) -> core::ValueReference {
    match v {
        ValueReference::Input(n) => core::ValueReference::input(n),
        ValueReference::StepOutput { step_id, name } => {
            core::ValueReference::step_output(step_id, name)
        }
        ValueReference::Literal(v) => {
            core::ValueReference::literal(core::FlowValue::from_legacy_json(v.clone()))
        }
        ValueReference::Coalesce(v) => core::ValueReference::coalesce(v.iter().map(reference)),
    }
}
fn text(v: &TextTemplate) -> core::TextTemplate {
    core::TextTemplate::parts(v.parts.iter().map(|v| match v {
        TemplatePart::Literal(v) => core::TemplatePart::Literal(v.clone()),
        TemplatePart::Input(v) => core::TemplatePart::Input(v.clone()),
        TemplatePart::StepOutput { step_id, name } => {
            core::TemplatePart::step_output(step_id, name)
        }
        TemplatePart::Coalesce(v) => core::TemplatePart::Coalesce(v.iter().map(text).collect()),
        TemplatePart::Calc(v) => {
            core::TemplatePart::Calc(core::calc::Expression::parse(v).expect("validated v1 calc"))
        }
    }))
}
fn json(v: &JsonTemplate) -> core::ValueReference {
    match v {
        JsonTemplate::Literal(v) => {
            core::ValueReference::literal(core::FlowValue::from_legacy_json(v.clone()))
        }
        JsonTemplate::Input(v) => core::ValueReference::input(v),
        JsonTemplate::String(v) => core::ValueReference::String(text(v)),
        JsonTemplate::StepOutput { step_id, name } => {
            core::ValueReference::step_output(step_id, name)
        }
        JsonTemplate::Coalesce(v) => core::ValueReference::coalesce(v.iter().map(json)),
        JsonTemplate::Array(v) => core::ValueReference::array(v.iter().map(json)),
        JsonTemplate::Object(v) => {
            core::ValueReference::object(v.iter().map(|(k, v)| (k.clone(), json(v))))
        }
        JsonTemplate::Calc(v) => {
            core::ValueReference::Calc(core::calc::Expression::parse(v).expect("validated v1 calc"))
        }
    }
}
fn condition(c: &CompiledCondition) -> core::ConditionExpr {
    match c {
        CompiledCondition::Eq(a, b) => core::ConditionExpr::Eq(json(a), json(b)),
        CompiledCondition::Ne(a, b) => core::ConditionExpr::Ne(json(a), json(b)),
        CompiledCondition::Gt(a, b) => core::ConditionExpr::Gt(json(a), json(b)),
        CompiledCondition::Gte(a, b) => core::ConditionExpr::Gte(json(a), json(b)),
        CompiledCondition::Lt(a, b) => core::ConditionExpr::Lt(json(a), json(b)),
        CompiledCondition::Lte(a, b) => core::ConditionExpr::Lte(json(a), json(b)),
        CompiledCondition::In(a, b) => core::ConditionExpr::In(json(a), json(b)),
        CompiledCondition::And(v) => core::ConditionExpr::And(v.iter().map(condition).collect()),
        CompiledCondition::Or(v) => core::ConditionExpr::Or(v.iter().map(condition).collect()),
        CompiledCondition::Not(v) => core::ConditionExpr::Not(Box::new(condition(v))),
    }
}
#[derive(Clone)]
pub(crate) struct HttpDomain {
    pub id: String,
    pub request: CompiledRequest,
    pub checks: Vec<CompiledCheck>,
    pub exports: Vec<CompiledExport>,
}
impl core::DomainStep for HttpDomain {
    fn compile(
        &self,
        _: &core::DiagnosticLocation,
    ) -> Result<core::StepContract, Vec<core::Diagnostic>> {
        let mut reads = BTreeMap::new();
        let r = &self.request.template;
        let shared = self.request.bindings.as_ref().map(|bindings| {
            Arc::new(
                bindings
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            match v.parts.as_slice() {
                                [TemplatePart::Input(n)] => core::ValueReference::input(n),
                                [TemplatePart::StepOutput { step_id, name }] => {
                                    core::ValueReference::step_output(step_id, name)
                                }
                                _ => core::ValueReference::String(text(v)),
                            },
                        )
                    })
                    .collect(),
            )
        });
        let scope = |value| match &shared {
            None => value,
            Some(bindings) => core::ValueReference::SharedScope {
                bindings: Arc::clone(bindings),
                value: Box::new(value),
            },
        };
        reads.insert(
            "url".into(),
            scope(core::ValueReference::String(text(&r.url))),
        );
        for (i, (name, value)) in r.headers.iter().enumerate() {
            reads.insert(
                format!("header.{i}.name"),
                scope(core::ValueReference::String(text(name))),
            );
            reads.insert(
                format!("header.{i}.value"),
                scope(core::ValueReference::String(text(value))),
            );
        }
        if let Some(AuthTemplate::HmacSha256 { secret, .. }) = &r.auth {
            reads.insert(
                "secret".into(),
                scope(core::ValueReference::String(text(secret))),
            );
        }
        let body = match &r.body {
            BodyTemplate::None => None,
            BodyTemplate::JsonValue(v) => Some(json(v)),
            BodyTemplate::Json(v)
            | BodyTemplate::Raw(v)
            | BodyTemplate::File(v)
            | BodyTemplate::UrlEncoded(v) => Some(core::ValueReference::String(text(v))),
        };
        if let Some(body) = body {
            reads.insert("body".into(), scope(body));
        }
        for (i, check) in self.checks.iter().enumerate() {
            let value = match check {
                CompiledCheck::JsonValue { expected, .. } => Some(json(expected)),
                CompiledCheck::HeaderContains { expected, .. }
                | CompiledCheck::BodyContains { expected } => {
                    Some(core::ValueReference::String(text(expected)))
                }
                _ => None,
            };
            if let Some(value) = value {
                reads.insert(format!("check.{i}"), value);
            }
        }
        Ok(core::StepContract {
            reads,
            writes: self
                .exports
                .iter()
                .map(|v| {
                    (
                        v.name.clone(),
                        core::OutputSpec {
                            sensitive: v.sensitive,
                        },
                    )
                })
                .collect(),
            executor: Arc::new(self.clone()),
        })
    }
}
