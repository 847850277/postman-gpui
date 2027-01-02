use std::{collections::BTreeMap, fmt};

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

/// A typed value with monotonic sensitivity. Debug/Serialize use redacted JSON projection.
/// Raw access and lossless persistence are explicitly named operations.
#[derive(Clone, PartialEq, Eq)]
pub struct FlowValue {
    value: FlowValueKind,
    sensitive: bool,
    /// True when the entire value (not merely a descendant or sensitive key)
    /// was explicitly marked sensitive (e.g. `sensitive: true` input or `.sensitive()`).
    whole_sensitive: bool,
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
            whole_sensitive: false,
        }
    }
    pub fn null() -> Self {
        Self::new(FlowValueKind::Null)
    }
    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self.whole_sensitive = true;
        self
    }
    pub fn is_sensitive(&self) -> bool {
        self.sensitive
    }
    /// True when the whole value itself was marked sensitive rather than only
    /// containing a sensitive descendant or sensitive object key.
    pub fn is_whole_sensitive(&self) -> bool {
        self.whole_sensitive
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
    /// Unredacted projection for values originating in ordinary JSON. Retains
    /// the source integer/float distinction and does not interpret user keys.
    /// For lossless storage of arbitrary kernel types use to_typed_json.
    pub fn to_plain_json(&self) -> Value {
        match &self.value {
            FlowValueKind::Int(n) => serde_json::Number::from_i128(*n)
                .map(Value::Number)
                .unwrap_or_else(|| self.to_json()),
            FlowValueKind::Decimal(n) => n
                .to_string()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .unwrap_or_else(|| self.to_json()),
            FlowValueKind::Array(items) => {
                Value::Array(items.iter().map(Self::to_plain_json).collect())
            }
            FlowValueKind::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_plain_json()))
                    .collect(),
            ),
            _ => self.to_json(),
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
    /// Unredacted text conversion used by kernel interpolation and domain encoders.
    pub fn as_text(&self) -> String {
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
        Self {
            // Descendant sensitivity is reconstructed by FlowValue::new.
            // This bit records only an explicit mark on this node.
            sensitive: v.whole_sensitive,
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
        let value = Self::new(match w.value {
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
        Ok(value)
    }
}
