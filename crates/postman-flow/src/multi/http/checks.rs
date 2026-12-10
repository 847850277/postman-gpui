use super::*;
use http_flow::protocol::BoundedJsonPath;
use serde_json::value::RawValue;
mod exact;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    path: String,
    predicate: Predicate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected: Option<Expr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pattern: Option<String>,
}
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Predicate {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
    In,
    Exists,
    NotNull,
    Len,
    Matches,
}
pub(super) struct JsonCheck {
    path: BoundedJsonPath,
    predicate: Predicate,
    regex: Option<regex::Regex>,
}
impl Source {
    pub(super) fn compile(self, at: &Location) -> Result<(JsonCheck, Option<Expr>), FlowProblem> {
        let path = BoundedJsonPath::compile(&self.path)
            .map_err(|_| diagnostic("InvalidJsonPath", &at.child("path")))?;
        let expected = !matches!(
            self.predicate,
            Predicate::Exists | Predicate::NotNull | Predicate::Matches
        );
        if expected != self.expected.is_some()
            || self.pattern.is_some() != matches!(self.predicate, Predicate::Matches)
        {
            return Err(at.error("InvalidCheck","Invalid predicate operands","Comparisons and len require expected; matches requires pattern; exists and not_null take neither.").into());
        }
        let regex=self.pattern.map(|p| {
            if p.len()>4096 {return Err(());}
            regex::RegexBuilder::new(&p).size_limit(1_048_576).dfa_size_limit(2_097_152).nest_limit(64).build().map_err(|_|())
        }).transpose().map_err(|_|at.child("pattern").error("InvalidRegex","Invalid or oversized regular expression","Use a bounded Rust regex pattern; lookaround and backreferences are unsupported."))?;
        Ok((
            JsonCheck {
                path,
                predicate: self.predicate,
                regex,
            },
            self.expected,
        ))
    }
}
fn compare(actual: &FlowValue, expected: &FlowValue) -> Result<std::cmp::Ordering, &'static str> {
    match (actual.value(), expected.value()) {
        (FlowValueKind::Int(a), FlowValueKind::Int(b)) => Ok(a.cmp(b)),
        (FlowValueKind::Decimal(a), FlowValueKind::Decimal(b)) => Ok(a.cmp(b)),
        (FlowValueKind::Int(a), FlowValueKind::Decimal(b)) => Ok(b.cmp(&(*a).into()).reverse()),
        (FlowValueKind::Decimal(a), FlowValueKind::Int(b)) => Ok(a.cmp(&(*b).into())),
        (FlowValueKind::String(a), FlowValueKind::String(b)) => Ok(a.cmp(b)),
        _ => Err("HTTP JSON comparison requires matching string or numeric types"),
    }
}
impl JsonCheck {
    pub(super) fn evaluate(
        &self,
        body: &RawValue,
        expected: Option<&FlowValue>,
    ) -> Result<bool, &'static str> {
        let actual = exact::select(&self.path, body)?;
        let exists = actual.as_ref().is_some_and(|v| {
            !self.path.is_multiple()
                || matches!(v.value(), FlowValueKind::Array(v) if !v.is_empty())
        });
        if matches!(self.predicate, Predicate::Exists) {
            return Ok(exists);
        }
        if matches!(self.predicate, Predicate::NotNull) {
            return Ok(exists
                && actual
                    .as_ref()
                    .is_some_and(|v| !matches!(v.value(), FlowValueKind::Null)));
        }
        let actual = actual.ok_or("JSONPath value is unavailable")?;
        if let Some(regex) = &self.regex {
            let FlowValueKind::String(text) = actual.value() else {
                return Err("matches requires a string");
            };
            if text.len() > 1_048_576 {
                return Err("regex input exceeds byte budget");
            }
            return Ok(regex.is_match(text));
        }
        let expected = expected.ok_or("check expected value is unavailable")?;
        Ok(match self.predicate {
            Predicate::Eq => exact::matches(&actual, expected),
            Predicate::Ne => !exact::matches(&actual, expected),
            Predicate::Gt => compare(&actual, expected)?.is_gt(),
            Predicate::Gte => !compare(&actual, expected)?.is_lt(),
            Predicate::Lt => compare(&actual, expected)?.is_lt(),
            Predicate::Lte => !compare(&actual, expected)?.is_gt(),
            Predicate::In => match expected.value() {
                FlowValueKind::Array(items) if items.len() <= 100_000 => {
                    items.iter().any(|v| exact::matches(&actual, v))
                }
                _ => return Err("in requires a bounded expected array"),
            },
            Predicate::Len => {
                let value = ValueReference::Len(Box::new(ValueReference::literal(actual)))
                    .constant_value()
                    .ok_or("len operand is invalid or exceeds budget")?;
                compare(&value, expected)?.is_eq()
            }
            Predicate::Exists | Predicate::NotNull | Predicate::Matches => {
                unreachable!("handled before expected operand")
            }
        })
    }
}

pub(super) enum Plan {
    Legacy(CompiledCheck<(), ()>),
    Equality(BoundedJsonPath),
    Json(JsonCheck),
}
impl Plan {
    pub(super) fn read_name(&self, index: usize) -> String {
        if matches!(self, Self::Json(_)) {
            format!("json_check_{index}")
        } else {
            format!("check_{index}")
        }
    }
    pub(super) fn expected_error(&self) -> bool {
        matches!(self, Self::Legacy(CompiledCheck::Error(_)))
    }
    pub(super) fn inspect(&self, response: Option<&HttpResponse>) -> String {
        match self {
            Self::Legacy(c) => protocol::inspect_check(c, response),
            _ => "Typed JSON response assertion (operands hidden)".into(),
        }
    }
    pub(super) fn evaluate(
        &self,
        response: Result<&HttpResponse, &HttpError>,
        expected: Option<&FlowValue>,
    ) -> Result<protocol::CheckResult, StepError> {
        if let Self::Legacy(c) = self {
            return Ok(match response {
                Ok(r) => protocol::evaluate_check(c, r, || {
                    Ok(wire_value(expected.ok_or("expected value unavailable")?))
                }),
                Err(e) => protocol::evaluate_error_check(c, e),
            });
        }
        let success = match response {
            Err(_) => false,
            Ok(r) => {
                if r.body.len() > 8 * 1024 * 1024 {
                    return Err(StepError::new(
                        "HttpCheckEvaluation",
                        "JSON response exceeds check byte budget",
                    ));
                }
                let json = serde_json::from_str::<&RawValue>(&r.body).map_err(|_| {
                    StepError::new("HttpCheckEvaluation", "response is not valid JSON")
                })?;
                match self {
                    Self::Json(c) => c
                        .evaluate(json, expected)
                        .map_err(|e| StepError::new("HttpCheckEvaluation", e))?,
                    Self::Equality(path) => exact::select(path, json)
                        .map_err(|e| StepError::new("HttpCheckEvaluation", e))?
                        .as_ref()
                        .zip(expected)
                        .is_some_and(|(a, b)| exact::matches(a, b)),
                    Self::Legacy(_) => unreachable!(),
                }
            }
        };
        Ok(protocol::CheckResult {
            description: "Typed JSON response assertion".into(),
            success,
            message: (!success).then(|| "HTTP JSON check failed".into()),
        })
    }
}
