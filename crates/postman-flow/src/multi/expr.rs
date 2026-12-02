use common_flow::{calc, ConditionExpr, FlowValue, TemplatePart, TextTemplate, ValueReference};
use serde::{de::Error, Deserialize, Deserializer};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StepRef {
    pub step: String,
    #[serde(alias = "output")]
    pub name: String,
}

#[derive(Clone)]
pub(super) struct Expr(pub ValueReference);

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Tagged {
    Literal(Value),
    Typed(Value),
    Input(String),
    Output(StepRef),
    Calc(String),
    Coalesce(Vec<Expr>),
    Concat(Vec<Expr>),
    String(Box<Expr>),
    Array(Vec<Expr>),
    Object(BTreeMap<String, Expr>),
    IterationFailures(bool),
}

impl<'de> Deserialize<'de> for Expr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let expr = if value.get("step").is_some() {
            Tagged::Output(serde_json::from_value(value).map_err(D::Error::custom)?)
        } else if let Value::String(text) = value {
            Tagged::Literal(Value::String(text))
        } else {
            serde_json::from_value(value).map_err(D::Error::custom)?
        };
        Ok(Self(match expr {
            Tagged::Literal(v) => ValueReference::literal(FlowValue::from_json(v)),
            Tagged::Typed(v) => {
                ValueReference::literal(FlowValue::from_typed_json(v).map_err(D::Error::custom)?)
            }
            Tagged::Input(v) => ValueReference::input(v),
            Tagged::Output(v) => ValueReference::step_output(v.step, v.name),
            Tagged::Calc(v) => ValueReference::Calc(
                calc::Expression::parse_decimal(&v, calc::DecimalContext::default())
                    .map_err(D::Error::custom)?,
            ),
            Tagged::Coalesce(v) => ValueReference::coalesce(v.into_iter().map(|v| v.0)),
            Tagged::Array(v) => ValueReference::array(v.into_iter().map(|v| v.0)),
            Tagged::Object(v) => ValueReference::object(v.into_iter().map(|(k, v)| (k, v.0))),
            Tagged::String(v) => concat(vec![*v]),
            Tagged::Concat(v) => concat(v),
            Tagged::IterationFailures(true) => ValueReference::IterationFailures,
            Tagged::IterationFailures(false) => {
                return Err(D::Error::custom("iteration_failures requires true"))
            }
        }))
    }
}

// Lexical slots allow any typed expression to use the kernel's text conversion.
fn concat(parts: Vec<Expr>) -> ValueReference {
    let mut bindings = BTreeMap::new();
    let text = TextTemplate::parts(parts.into_iter().enumerate().map(|(index, part)| {
        let key = format!("part_{index}");
        bindings.insert(key.clone(), part.0);
        TemplatePart::Input(key)
    }));
    ValueReference::Scope {
        bindings,
        value: Box::new(ValueReference::String(text)),
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Condition {
    Eq(Expr, Expr),
    Ne(Expr, Expr),
    Gt(Expr, Expr),
    Gte(Expr, Expr),
    Lt(Expr, Expr),
    Lte(Expr, Expr),
    In(Expr, Expr),
    And(Vec<Condition>),
    Or(Vec<Condition>),
    Not(Box<Condition>),
}
impl From<Condition> for ConditionExpr {
    fn from(value: Condition) -> Self {
        match value {
            Condition::Eq(a, b) => Self::Eq(a.0, b.0),
            Condition::Ne(a, b) => Self::Ne(a.0, b.0),
            Condition::Gt(a, b) => Self::Gt(a.0, b.0),
            Condition::Gte(a, b) => Self::Gte(a.0, b.0),
            Condition::Lt(a, b) => Self::Lt(a.0, b.0),
            Condition::Lte(a, b) => Self::Lte(a.0, b.0),
            Condition::In(a, b) => Self::In(a.0, b.0),
            Condition::And(v) => Self::And(v.into_iter().map(Into::into).collect()),
            Condition::Or(v) => Self::Or(v.into_iter().map(Into::into).collect()),
            Condition::Not(v) => Self::Not(Box::new((*v).into())),
        }
    }
}
