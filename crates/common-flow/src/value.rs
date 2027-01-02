use std::{collections::BTreeMap, fmt, sync::Arc};

use bigdecimal::BigDecimal;
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Value};

/// Execution data. Strings are never guessed to be numbers, bytes or timestamps.
#[derive(Clone, PartialEq, Eq)]
pub enum FlowValueKind {
    Null,
    Bool(bool),
    Int(i128),
    Decimal(BigDecimal),
    String(String),
    Bytes(Vec<u8>),
    Array(Vec<FlowValue>),
    Object(BTreeMap<String, FlowValue>),
    /// Preserves the instant, nanoseconds, fixed UTC offset and optional domain zone identifier.
    /// The kernel does not infer or validate IANA zone names against a timezone database.
    Timestamp {
        value: DateTime<FixedOffset>,
        timezone: Option<String>,
    },
}

#[derive(PartialEq, Eq)]
enum LegacyJsonFormat {
    Number(serde_json::Number),
    ObjectOrder(Vec<String>),
}

/// A typed value with monotonic sensitivity. Debug/Serialize use redacted JSON projection.
/// Raw access and lossless persistence are explicitly named operations.
#[derive(Clone, PartialEq, Eq)]
pub struct FlowValue {
    value: FlowValueKind,
    sensitive: bool,
    legacy_format: Option<Arc<LegacyJsonFormat>>,
    legacy_sensitive: Option<bool>,
}

impl FlowValue {
    pub fn new(value: FlowValueKind) -> Self {
        let sensitive = match &value {
            FlowValueKind::Array(items) => items.iter().any(Self::is_sensitive),
            FlowValueKind::Object(fields) => fields
                .iter()
                .any(|(key, value)| crate::inspection::sensitive_name(key) || value.is_sensitive()),
            _ => false,
        };
        Self {
            value,
            sensitive,
            legacy_format: None,
            legacy_sensitive: None,
        }
    }
    pub fn null() -> Self {
        Self::new(FlowValueKind::Null)
    }
    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        if self.legacy_sensitive.is_some() {
            self.legacy_sensitive = Some(true);
        }
        self
    }
    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }
    pub fn value(&self) -> &FlowValueKind {
        &self.value
    }
    pub(crate) fn taint(mut self, sensitive: bool) -> Self {
        if sensitive {
            self = self.sensitive();
        }
        self
    }
    /// Protect an adapter-classified credential or alias in inspection and
    /// observations while preserving v1's explicit execution sensitivity.
    pub fn taint_inspection(mut self, sensitive: bool) -> Self {
        self.legacy_sensitive.get_or_insert(self.sensitive);
        self.sensitive |= sensitive;
        self
    }
    /// V1's explicit execution taint. Safe Debug/Serialize still use all inferred taint.
    pub fn is_legacy_sensitive(&self) -> bool {
        self.legacy_sensitive.unwrap_or(self.sensitive)
    }
    pub fn inspection(&self) -> Value {
        if self.sensitive {
            json!("[REDACTED]")
        } else {
            self.to_json()
        }
    }
    /// Explicit unredacted JSON projection; not a lossless wire format.
    /// Decimal and integers outside ±(2^53−1) use tagged decimal strings. Bytes use
    /// tagged lowercase hex. Timestamps use tagged RFC3339 with offset + zone metadata.
    /// Null/bool/safe integers/strings/arrays/objects project naturally. Object keys
    /// are sorted. Use `to_typed_json` for unambiguous, sensitivity-preserving storage.
    pub fn to_json(&self) -> Value {
        match &self.value {
            FlowValueKind::Null => Value::Null,
            FlowValueKind::Bool(v) => json!(v),
            FlowValueKind::Int(v)
                if (-9_007_199_254_740_991..=9_007_199_254_740_991).contains(v) =>
            {
                json!(*v as i64)
            }
            FlowValueKind::Int(v) => json!({"$flow": "int", "value": v.to_string()}),
            FlowValueKind::Decimal(v) => json!({"$flow": "decimal", "value": v.to_string()}),
            FlowValueKind::String(v) => json!(v),
            FlowValueKind::Bytes(v) => {
                json!({"$flow": "bytes", "encoding": "hex", "value": v.iter().map(|b| format!("{b:02x}")).collect::<String>()})
            }
            FlowValueKind::Timestamp { value, timezone } => {
                json!({"$flow": "timestamp", "value": value.to_rfc3339(), "timezone": timezone})
            }
            FlowValueKind::Array(v) => Value::Array(v.iter().map(Self::to_json).collect()),
            FlowValueKind::Object(v) => {
                Value::Object(v.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
            }
        }
    }
    /// Explicitly unredacted, tagged, lossless serialization (including sensitivity).
    /// Unlike JSON projection, tagged-looking user objects cannot collide with types.
    pub fn to_typed_json(&self) -> Value {
        serde_json::to_value(WireValue::from(self)).expect("typed value serialization")
    }
    pub fn from_typed_json(value: Value) -> Result<Self, String> {
        // Do not return serde's error text: it may quote sensitive source values.
        let wire: WireValue =
            serde_json::from_value(value).map_err(|_| "invalid typed flow value")?;
        wire.try_into()
    }
    /// Import ordinary JSON without interpreting tagged objects or timestamp-like strings.
    pub fn from_json(value: Value) -> Self {
        Self::new(match value {
            Value::Null => FlowValueKind::Null,
            Value::Bool(v) => FlowValueKind::Bool(v),
            Value::Number(v) => {
                if let Some(n) = v.as_i64() {
                    FlowValueKind::Int(n.into())
                } else if let Some(n) = v.as_u64() {
                    FlowValueKind::Int(n.into())
                } else {
                    FlowValueKind::Decimal(v.to_string().parse().expect("JSON number"))
                }
            }
            Value::String(v) => FlowValueKind::String(v),
            Value::Array(v) => FlowValueKind::Array(v.into_iter().map(Self::from_json).collect()),
            Value::Object(v) => FlowValueKind::Object(
                v.into_iter()
                    .map(|(k, v)| (k, Self::from_json(v)))
                    .collect(),
            ),
        })
    }
    /// Import v1 JSON, retaining its integer/float spelling and explicit sensitivity policy.
    /// Credential discovery for display belongs to the legacy facade's bounded inspector.
    pub fn from_legacy_json(value: Value) -> Self {
        let format = match &value {
            Value::Number(n) => Some(LegacyJsonFormat::Number(n.clone())),
            Value::Object(fields) if !fields.keys().is_sorted() => Some(
                LegacyJsonFormat::ObjectOrder(fields.keys().cloned().collect()),
            ),
            _ => None,
        };
        let kind = match value {
            Value::Array(v) => {
                FlowValueKind::Array(v.into_iter().map(Self::from_legacy_json).collect())
            }
            Value::Object(v) => FlowValueKind::Object(
                v.into_iter()
                    .map(|(k, v)| (k, Self::from_legacy_json(v)))
                    .collect(),
            ),
            v => Self::from_json(v).value,
        };
        let mut result = Self::legacy(kind);
        result.legacy_format = format.map(Arc::new);
        result
    }
    pub(crate) fn legacy(value: FlowValueKind) -> Self {
        let sensitive = match &value {
            FlowValueKind::Array(v) => v.iter().any(Self::is_legacy_sensitive),
            FlowValueKind::Object(v) => v.values().any(Self::is_legacy_sensitive),
            _ => false,
        };
        Self {
            legacy_sensitive: Some(sensitive),
            ..Self::new(value)
        }
    }
    /// Explicit unredacted v1 projection. Native Decimal/large Int projection is unchanged.
    pub fn to_legacy_json(&self) -> Value {
        if let Some(LegacyJsonFormat::Number(number)) = self.legacy_format.as_deref() {
            return Value::Number(number.clone());
        }
        match &self.value {
            FlowValueKind::Int(v) => i64::try_from(*v)
                .map(Value::from)
                .or_else(|_| u64::try_from(*v).map(Value::from))
                .unwrap_or_else(|_| self.to_json()),
            FlowValueKind::Decimal(v) => v
                .to_string()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .unwrap_or_else(|| self.to_json()),
            FlowValueKind::Array(v) => Value::Array(v.iter().map(Self::to_legacy_json).collect()),
            FlowValueKind::Object(fields) => {
                let object = if let Some(LegacyJsonFormat::ObjectOrder(keys)) =
                    self.legacy_format.as_deref()
                {
                    keys.iter()
                        .map(|key| (key.clone(), fields[key].to_legacy_json()))
                        .collect()
                } else {
                    fields
                        .iter()
                        .map(|(key, value)| (key.clone(), value.to_legacy_json()))
                        .collect()
                };
                Value::Object(object)
            }
            _ => self.to_json(),
        }
    }
    pub fn legacy_text(&self) -> String {
        match &self.value {
            FlowValueKind::String(v) => v.clone(),
            _ => self.to_legacy_json().to_string(),
        }
    }
    pub(crate) fn as_text(&self) -> String {
        match &self.value {
            FlowValueKind::String(v) => v.clone(),
            FlowValueKind::Int(v) => v.to_string(),
            FlowValueKind::Decimal(v) => v.to_string(),
            _ => self.to_json().to_string(),
        }
    }
}

impl fmt::Debug for FlowValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inspection().fmt(f)
    }
}
impl fmt::Debug for FlowValueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A raw variant has no sensitivity wrapper; do not accidentally log its content.
        f.write_str(match self {
            Self::Null => "Null",
            Self::Bool(_) => "Bool(..)",
            Self::Int(_) => "Int(..)",
            Self::Decimal(_) => "Decimal(..)",
            Self::String(_) => "String(..)",
            Self::Bytes(_) => "Bytes(..)",
            Self::Array(_) => "Array(..)",
            Self::Object(_) => "Object(..)",
            Self::Timestamp { .. } => "Timestamp(..)",
        })
    }
}
impl Serialize for FlowValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.inspection().serialize(serializer)
    }
}
impl From<&str> for FlowValue {
    fn from(v: &str) -> Self {
        v.to_owned().into()
    }
}
impl From<String> for FlowValue {
    fn from(v: String) -> Self {
        Self::new(FlowValueKind::String(v))
    }
}
impl From<i64> for FlowValue {
    fn from(v: i64) -> Self {
        Self::new(FlowValueKind::Int(v.into()))
    }
}
impl From<i128> for FlowValue {
    fn from(v: i128) -> Self {
        Self::new(FlowValueKind::Int(v))
    }
}
impl From<bool> for FlowValue {
    fn from(v: bool) -> Self {
        Self::new(FlowValueKind::Bool(v))
    }
}
impl From<BigDecimal> for FlowValue {
    fn from(v: BigDecimal) -> Self {
        Self::new(FlowValueKind::Decimal(v))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireValue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_sensitive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_number: Option<serde_json::Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_key_order: Option<Vec<String>>,
    sensitive: bool,
    value: WireKind,
}
#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum WireKind {
    Null,
    Bool(bool),
    Int(String),
    Decimal {
        coefficient: String,
        scale: i64,
    },
    String(String),
    Bytes(Vec<u8>),
    Array(Vec<WireValue>),
    Object(BTreeMap<String, WireValue>),
    Timestamp {
        value: DateTime<FixedOffset>,
        timezone: Option<String>,
    },
}
impl From<&FlowValue> for WireValue {
    fn from(v: &FlowValue) -> Self {
        let (legacy_number, legacy_key_order) = match v.legacy_format.as_deref() {
            Some(LegacyJsonFormat::Number(n)) => (Some(n.clone()), None),
            Some(LegacyJsonFormat::ObjectOrder(keys)) => (None, Some(keys.clone())),
            None => (None, None),
        };
        Self {
            legacy_sensitive: v.legacy_sensitive,
            legacy_number,
            legacy_key_order,
            sensitive: v.sensitive,
            value: match &v.value {
                FlowValueKind::Null => WireKind::Null,
                FlowValueKind::Bool(v) => WireKind::Bool(*v),
                FlowValueKind::Int(v) => WireKind::Int(v.to_string()),
                FlowValueKind::Decimal(v) => {
                    let (coefficient, scale) = v.as_bigint_and_exponent();
                    WireKind::Decimal {
                        coefficient: coefficient.to_string(),
                        scale,
                    }
                }
                FlowValueKind::String(v) => WireKind::String(v.clone()),
                FlowValueKind::Bytes(v) => WireKind::Bytes(v.clone()),
                FlowValueKind::Array(v) => WireKind::Array(v.iter().map(Self::from).collect()),
                FlowValueKind::Object(v) => {
                    WireKind::Object(v.iter().map(|(k, v)| (k.clone(), Self::from(v))).collect())
                }
                FlowValueKind::Timestamp { value, timezone } => WireKind::Timestamp {
                    value: *value,
                    timezone: timezone.clone(),
                },
            },
        }
    }
}
impl TryFrom<WireValue> for FlowValue {
    type Error = String;
    fn try_from(w: WireValue) -> Result<Self, Self::Error> {
        let mut value = Self::new(match w.value {
            WireKind::Null => FlowValueKind::Null,
            WireKind::Bool(v) => FlowValueKind::Bool(v),
            WireKind::Int(v) => FlowValueKind::Int(v.parse().map_err(|_| "invalid int")?),
            WireKind::Decimal { coefficient, scale } => FlowValueKind::Decimal(BigDecimal::new(
                coefficient
                    .parse()
                    .map_err(|_| "invalid decimal coefficient")?,
                scale,
            )),
            WireKind::String(v) => FlowValueKind::String(v),
            WireKind::Bytes(v) => FlowValueKind::Bytes(v),
            WireKind::Array(v) => FlowValueKind::Array(
                v.into_iter()
                    .map(Self::try_from)
                    .collect::<Result<_, _>>()?,
            ),
            WireKind::Object(v) => FlowValueKind::Object(
                v.into_iter()
                    .map(|(k, v)| Ok((k, Self::try_from(v)?)))
                    .collect::<Result<_, String>>()?,
            ),
            WireKind::Timestamp { value, timezone } => FlowValueKind::Timestamp { value, timezone },
        })
        .taint(w.sensitive);
        if let Some(number) = w.legacy_number {
            if Self::from_json(Value::Number(number.clone())).value != value.value {
                return Err("legacy number does not match typed value".into());
            }
            value.legacy_format = Some(Arc::new(LegacyJsonFormat::Number(number)));
        }
        if let Some(keys) = w.legacy_key_order {
            let FlowValueKind::Object(fields) = &value.value else {
                return Err("legacy key order requires an object".into());
            };
            let mut ordered: Vec<_> = keys.iter().collect();
            ordered.sort_unstable();
            if !ordered.into_iter().eq(fields.keys()) {
                return Err("legacy key order does not match object fields".into());
            }
            value.legacy_format = Some(Arc::new(LegacyJsonFormat::ObjectOrder(keys)));
        }
        value.legacy_sensitive = w.legacy_sensitive;
        Ok(value)
    }
}
