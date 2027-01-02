use common_flow::{
    calc, ConditionExpr, FlowValue, TemplatePart, TextTemplate, ValuePathSegment, ValueReference,
};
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
    Array(Vec<Expr>),
    Object(BTreeMap<String, Expr>),
    Merge(Vec<Expr>),
    Map(Box<Map>),
    Filter(Box<Filter>),
    Get(Get),
    IterationFailures(bool),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Map {
    items: Box<Expr>,
    #[serde(rename = "as")]
    item_name: String,
    #[serde(
        default,
        deserialize_with = "index_name",
        skip_serializing_if = "Option::is_none"
    )]
    index_as: Option<String>,
    max_items: std::num::NonZeroUsize,
    value: Box<Expr>,
}

fn index_name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    items: Box<Expr>,
    #[serde(rename = "as")]
    item_name: String,
    max_items: std::num::NonZeroUsize,
    #[serde(rename = "where")]
    condition: Box<Condition>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Get {
    value: Box<Expr>,
    #[serde(with = "get_path")]
    path: Vec<ValuePathSegment>,
    // An explicit null is not an expression; use {literal: null} instead.
    #[serde(
        default,
        deserialize_with = "get_default",
        skip_serializing_if = "Option::is_none"
    )]
    default: Option<Box<Expr>>,
}

fn get_default<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Box<Expr>>, D::Error> {
    Expr::deserialize(d).map(|expr| Some(Box::new(expr)))
}

pub(super) mod get_path;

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
            serde_path_to_error::deserialize(value).map(Tagged::Output)
        } else if let Value::String(_) = value {
            Ok(Tagged::Literal(value))
        } else {
            serde_path_to_error::deserialize(value)
        }
        .map_err(|error| {
            let message = error.inner().to_string();
            if message == "invalid get path" || message.starts_with("invalid get path at ") {
                let mut path = super::diagnostic::serde_field(error.path());
                if let Some(tail) = message.strip_prefix("invalid get path at ") {
                    if !tail.starts_with('[') {
                        path.push('.');
                    }
                    path.push_str(&super::diagnostic::safe_path(tail));
                }
                D::Error::custom(format!("invalid get path at {path}"))
            } else {
                D::Error::custom("invalid flow expression")
            }
        })?;
        if matches!(expr, Tagged::IterationFailures(false)) {
            return Err(D::Error::custom("invalid flow expression"));
        }
        Ok(Self(expr))
    }
}

impl Expr {
    #[cfg(feature = "http")]
    pub(super) fn is_interpolation(&self) -> bool {
        match &self.0 {
            Tagged::Concat(parts) => parts.len() > 1,
            Tagged::String(inner) => inner.is_interpolation(),
            _ => false,
        }
    }

    // Keep parts separate until the HTTP domain can identify private fragments.
    #[cfg(feature = "http")]
    pub(super) fn http_reference(self) -> ValueReference {
        match self.0 {
            Tagged::Concat(parts) => ValueReference::array(parts.into_iter().map(Self::into_ref)),
            Tagged::String(inner) => inner.http_reference(),
            _ => self.into_ref(),
        }
    }

    #[cfg(feature = "http")]
    pub(super) fn output(step: String, name: String) -> Self {
        Self(Tagged::Output(StepRef { step, name }))
    }

    pub(super) fn into_ref(self) -> ValueReference {
        match self.0 {
            Tagged::Literal(v) => ValueReference::literal(FlowValue::from_json(v)),
            Tagged::Typed(v) => ValueReference::literal(v),
            Tagged::Input(v) => ValueReference::input(v),
            Tagged::Output(v) => ValueReference::step_output(v.step, v.name),
            Tagged::Calc(v) => ValueReference::Calc(v.expression),
            Tagged::Coalesce(v) => ValueReference::coalesce(v.into_iter().map(Self::into_ref)),
            Tagged::Array(v) => ValueReference::array(v.into_iter().map(Self::into_ref)),
            Tagged::Merge(v) => ValueReference::merge(v.into_iter().map(Self::into_ref)),
            Tagged::Map(v) => ValueReference::map(
                v.items.into_ref(),
                v.item_name,
                v.index_as,
                v.max_items.get(),
                v.value.into_ref(),
            ),
            Tagged::Filter(v) => ValueReference::filter(
                v.items.into_ref(),
                v.item_name,
                v.max_items.get(),
                (*v.condition).into(),
            ),
            Tagged::Object(v) => {
                ValueReference::object(v.into_iter().map(|(k, v)| (k, v.into_ref())))
            }
            Tagged::Get(v) => ValueReference::get(
                v.value.into_ref(),
                v.path,
                v.default.map(|expr| expr.into_ref()),
            ),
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
