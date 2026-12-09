use super::*;

impl ValueReference {
    /// Qualify lexical step references in a statically expanded call. Inputs and
    /// literal data are never rewritten. The compiler still validates every reference.
    pub fn namespace_outputs(&mut self, prefix: &str) {
        if prefix.is_empty() {
            return;
        }
        match self {
            Self::StepOutput { step_id, .. } => *step_id = format!("{prefix}{step_id}"),
            Self::Len(v)
            | Self::Get { value: v, .. }
            | Self::Convert { value: v, .. }
            | Self::UrlEncode { value: v, .. } => v.namespace_outputs(prefix),
            Self::Coalesce(v) | Self::Array(v) => {
                v.iter_mut().for_each(|v| v.namespace_outputs(prefix))
            }
            Self::Object(v) => v.values_mut().for_each(|v| v.namespace_outputs(prefix)),
            Self::Calc(v) => qualify_calc(v, prefix),
            Self::String(v) => qualify_text(v, prefix),
            Self::Scope { bindings, .. } => {
                bindings
                    .values_mut()
                    .for_each(|v| v.namespace_outputs(prefix));
                // The inner expression has its own parameter namespace and cannot
                // access step outputs. Only caller-side bindings are qualified.
            }
            Self::Input(_) | Self::Literal(_) | Self::IterationFailures => (),
        }
    }
}
impl ConditionExpr {
    pub fn namespace_outputs(&mut self, prefix: &str) {
        match self {
            Self::Eq(a, b)
            | Self::Ne(a, b)
            | Self::Gt(a, b)
            | Self::Gte(a, b)
            | Self::Lt(a, b)
            | Self::Lte(a, b)
            | Self::In(a, b) => {
                a.namespace_outputs(prefix);
                b.namespace_outputs(prefix);
            }
            Self::And(v) | Self::Or(v) => v.iter_mut().for_each(|v| v.namespace_outputs(prefix)),
            Self::Not(v) => v.namespace_outputs(prefix),
        }
    }
}
fn qualify_calc(v: &mut Expression, prefix: &str) {
    v.map_variables(|s| {
        if s.contains('.') {
            format!("{prefix}{s}")
        } else {
            s.into()
        }
    });
}
fn qualify_text(v: &mut TextTemplate, prefix: &str) {
    for part in &mut v.parts {
        match part {
            TemplatePart::StepOutput { step_id, .. } => *step_id = format!("{prefix}{step_id}"),
            TemplatePart::Coalesce(v) => v.iter_mut().for_each(|v| qualify_text(v, prefix)),
            TemplatePart::Calc(v) => qualify_calc(v, prefix),
            TemplatePart::Input(_) | TemplatePart::Literal(_) => (),
        }
    }
}
