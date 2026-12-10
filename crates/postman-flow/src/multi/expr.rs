use common_flow::{calc, ConditionExpr, FlowValue, TemplatePart, TextTemplate, ValueReference};
use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StepRef {
    pub step: String,
    #[serde(alias = "output")]
    pub name: String,
}

#[derive(Clone)]
pub(super) struct Expr(Tagged);

impl Serialize for Expr {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.0 {
            Tagged::Literal(Value::String(text)) => text.serialize(s),
            other => other.serialize(s),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Tagged {
    Literal(Value),
    Typed(#[serde(with = "typed")] FlowValue),
    Input(String),
    Output(StepRef),
    Calc(Calculation),
    Coalesce(Vec<Expr>),
    Concat(Vec<Expr>),
    String(Box<Expr>),
    Len(Box<Expr>),
    ToString(Box<Expr>),
    ToInt(Box<Expr>),
    ToDecimal(Box<Expr>),
    UrlEncode(Encoding),
    Get(Access),
    Array(Vec<Expr>),
    Object(BTreeMap<String, Expr>),
    IterationFailures(bool),
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Access {
    value: Box<Expr>,
    path: Vec<Key>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum Key {
    Field(String),
    Index(usize),
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Encoding {
    value: Box<Expr>,
    #[serde(default)]
    mode: EncodingMode,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum EncodingMode {
    #[default]
    Component,
    Form,
}

#[derive(Clone)]
struct Calculation {
    source: String,
    expression: calc::Expression,
}
impl<'de> Deserialize<'de> for Calculation {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let source = String::deserialize(d)?;
        let expression = calc::Expression::parse_decimal(&source, Default::default())
            .map_err(D::Error::custom)?;
        Ok(Self { source, expression })
    }
}
impl Serialize for Calculation {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.source.serialize(s)
    }
}

mod typed {
    use super::*;
    pub(super) fn serialize<S: Serializer>(v: &FlowValue, s: S) -> Result<S::Ok, S::Error> {
        v.to_typed_json().serialize(s)
    }
    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<FlowValue, D::Error> {
        FlowValue::from_typed_json(Value::deserialize(d)?).map_err(D::Error::custom)
    }
}

impl<'de> Deserialize<'de> for Expr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let expr = if value.get("step").is_some() {
            serde_json::from_value(value).map(Tagged::Output)
        } else if let Value::String(_) = value {
            Ok(Tagged::Literal(value))
        } else {
            serde_json::from_value(value)
        }
        .map_err(|_| D::Error::custom("invalid flow expression"))?;
        if matches!(expr, Tagged::IterationFailures(false)) {
            return Err(D::Error::custom("invalid flow expression"));
        }
        Ok(Self(expr))
    }
}

impl Expr {
    pub(super) fn into_ref(self) -> ValueReference {
        match self.0 {
            Tagged::ToString(v) => ValueReference::Convert {
                value: Box::new(v.into_ref()),
                kind: common_flow::ValueConversion::String,
            },
            Tagged::ToInt(v) => ValueReference::Convert {
                value: Box::new(v.into_ref()),
                kind: common_flow::ValueConversion::Int,
            },
            Tagged::ToDecimal(v) => ValueReference::Convert {
                value: Box::new(v.into_ref()),
                kind: common_flow::ValueConversion::Decimal,
            },
            Tagged::UrlEncode(v) => ValueReference::UrlEncode {
                value: Box::new(v.value.into_ref()),
                mode: match v.mode {
                    EncodingMode::Component => common_flow::UrlEncoding::Component,
                    EncodingMode::Form => common_flow::UrlEncoding::Form,
                },
            },
            Tagged::Len(v) => ValueReference::Len(Box::new(v.into_ref())),
            Tagged::Get(v) => ValueReference::Get {
                value: Box::new(v.value.into_ref()),
                path: v
                    .path
                    .into_iter()
                    .map(|k| match k {
                        Key::Field(s) => common_flow::AccessKey::Field(s),
                        Key::Index(i) => common_flow::AccessKey::Index(i),
                    })
                    .collect(),
            },
            Tagged::Literal(v) => ValueReference::literal(FlowValue::from_json(v)),
            Tagged::Typed(v) => ValueReference::literal(v),
            Tagged::Input(v) => ValueReference::input(v),
            Tagged::Output(v) => ValueReference::step_output(v.step, v.name),
            Tagged::Calc(v) => ValueReference::Calc(v.expression),
            Tagged::Coalesce(v) => ValueReference::coalesce(v.into_iter().map(Self::into_ref)),
            Tagged::Array(v) => ValueReference::array(v.into_iter().map(Self::into_ref)),
            Tagged::Object(v) => {
                ValueReference::object(v.into_iter().map(|(k, v)| (k, v.into_ref())))
            }
            Tagged::String(v) => concat(vec![*v]),
            Tagged::Concat(v) => concat(v),
            Tagged::IterationFailures(_) => ValueReference::IterationFailures,
        }
    }
}

// Lexical slots allow any typed expression to use the kernel's text conversion.
fn concat(parts: Vec<Expr>) -> ValueReference {
    let mut bindings = BTreeMap::new();
    let text = TextTemplate::parts(parts.into_iter().enumerate().map(|(index, part)| {
        let key = format!("part_{index}");
        bindings.insert(key.clone(), part.into_ref());
        TemplatePart::Input(key)
    }));
    ValueReference::Scope {
        bindings,
        value: Box::new(ValueReference::String(text)),
    }
}
#[derive(Clone, Deserialize, Serialize)]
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
            Condition::Eq(a, b) => Self::Eq(a.into_ref(), b.into_ref()),
            Condition::Ne(a, b) => Self::Ne(a.into_ref(), b.into_ref()),
            Condition::Gt(a, b) => Self::Gt(a.into_ref(), b.into_ref()),
            Condition::Gte(a, b) => Self::Gte(a.into_ref(), b.into_ref()),
            Condition::Lt(a, b) => Self::Lt(a.into_ref(), b.into_ref()),
            Condition::Lte(a, b) => Self::Lte(a.into_ref(), b.into_ref()),
            Condition::In(a, b) => Self::In(a.into_ref(), b.into_ref()),
            Condition::And(v) => Self::And(v.into_iter().map(Into::into).collect()),
            Condition::Or(v) => Self::Or(v.into_iter().map(Into::into).collect()),
            Condition::Not(v) => Self::Not(Box::new((*v).into())),
        }
    }
}
