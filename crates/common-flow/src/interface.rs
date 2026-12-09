//! Typed, explicit lexical call boundaries. No filesystem or protocol knowledge.
use crate::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    Null,
    Bool,
    Int,
    Decimal,
    String,
    Bytes,
    Timestamp,
    Array,
    Object,
}
impl ValueType {
    pub fn accepts(self, value: &FlowValue) -> bool {
        matches!(
            (self, value.value()),
            (Self::Null, FlowValueKind::Null)
                | (Self::Bool, FlowValueKind::Bool(_))
                | (Self::Int, FlowValueKind::Int(_))
                | (Self::Decimal, FlowValueKind::Decimal(_))
                | (Self::String, FlowValueKind::String(_))
                | (Self::Bytes, FlowValueKind::Bytes(_))
                | (Self::Timestamp, FlowValueKind::Timestamp { .. })
                | (Self::Array, FlowValueKind::Array(_))
                | (Self::Object, FlowValueKind::Object(_))
        )
    }
}
#[derive(Clone)]
pub struct TypedBinding {
    pub name: String,
    pub value: ValueReference,
    pub value_type: ValueType,
    pub sensitive: bool,
}
#[derive(Clone)]
pub struct SubflowDefinition {
    pub inputs: Vec<TypedBinding>,
    pub body: GroupDefinition,
    pub finally: Option<CleanupDefinition>,
    pub output_types: std::collections::BTreeMap<String, ValueType>,
}

impl ValueReference {
    /// A conservative type hint for pure typed interface checking. Unknown or
    /// unavailable dynamic accesses still receive execution-time boundary checks.
    pub fn inferred_type(
        &self,
        inputs: &std::collections::BTreeMap<String, ValueType>,
    ) -> Option<ValueType> {
        if let Some(value) = self.constant_value() {
            return Some(match value.value() {
                FlowValueKind::Null => ValueType::Null,
                FlowValueKind::Bool(_) => ValueType::Bool,
                FlowValueKind::Int(_) => ValueType::Int,
                FlowValueKind::Decimal(_) => ValueType::Decimal,
                FlowValueKind::String(_) => ValueType::String,
                FlowValueKind::Bytes(_) => ValueType::Bytes,
                FlowValueKind::Timestamp { .. } => ValueType::Timestamp,
                FlowValueKind::Array(_) => ValueType::Array,
                FlowValueKind::Object(_) => ValueType::Object,
            });
        }
        match self {
            Self::Input(name) => inputs.get(name).copied(),
            Self::String(_) | Self::UrlEncode { .. } => Some(ValueType::String),
            Self::Len(_) => Some(ValueType::Int),
            Self::Convert { kind, .. } => Some(match kind {
                ValueConversion::String => ValueType::String,
                ValueConversion::Int => ValueType::Int,
                ValueConversion::Decimal => ValueType::Decimal,
            }),
            Self::Array(_) => Some(ValueType::Array),
            Self::Object(_) => Some(ValueType::Object),
            Self::Calc(_) => Some(ValueType::Decimal),
            _ => None,
        }
    }
}
