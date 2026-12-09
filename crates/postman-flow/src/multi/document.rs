mod compile;
mod modules;
pub(super) mod summary;
use super::FlowDiagnosticLocation as Location;
use super::{
    diagnostic::{decode, diagnostic, safe_id},
    expr::{Condition, Expr, StepRef},
    *,
};
use common_flow::FlowValue;
use serde::{de::Error, Deserialize, Deserializer, Serializer};
use serde_json::Value;

#[derive(Deserialize, Serialize, Default, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    #[serde(default)]
    pub nodes: BTreeMap<String, Position>,
}
#[derive(Deserialize, Serialize, Clone, Copy, Debug)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

pub enum Document {
    #[cfg(feature = "http")]
    V1(http_flow::FlowDocument),
    V2(MultiDocument),
}

/// Parse a draft. Cross-step validation occurs when the caller selects domains and compiles.
pub fn parse_document(source: &str) -> Result<Document, FlowProblem> {
    parse_versioned_document(source).1
}

/// Also return the declared schema version when a structurally invalid draft has one.
pub fn parse_versioned_document(source: &str) -> (Option<u64>, Result<Document, FlowProblem>) {
    let mut tree = match yaml::read(source) {
        Ok(v) => v,
        Err(e) => return (None, Err(e)),
    };
    let version = tree.get("schema_version").and_then(Value::as_u64);
    let result = match version {
        #[cfg(feature = "http")]
        Some(1) => http_flow::parse_flow_yaml(source)
            .map(Document::V1)
            .map_err(FlowProblem::LegacyDocument),
        #[cfg(not(feature = "http"))]
        Some(1) => Err(disabled("HTTP domain", &Location::at("schema_version"))),
        Some(2) => MultiDocument::parse(&mut tree).map(Document::V2),
        _ => Err(diagnostic("UnsupportedVersion", &Location::at("schema_version")).into()),
    };
    (version, result)
}

pub fn write_document_yaml(document: &Document) -> Result<String, FlowProblem> {
    match document {
        #[cfg(feature = "http")]
        Document::V1(doc) => http_flow::write_flow_yaml(doc).map_err(FlowProblem::LegacyDocument),
        Document::V2(doc) => {
            let at = Location::at("$");
            if doc
                .editor
                .nodes
                .values()
                .any(|p| !p.x.is_finite() || !p.y.is_finite())
            {
                return Err(diagnostic("Serialization", &at.child("editor.nodes")).into());
            }
            // Serialize through JSON so enum variants are maps, never YAML tags.
            let mut wire =
                serde_json::to_value(doc).map_err(|_| diagnostic("Serialization", &at))?;
            wire.sort_all_objects();
            #[derive(Clone, Serialize)]
            struct Canonical {
                schema_version: u8,
                #[serde(flatten)]
                fields: serde_json::Map<String, Value>,
            }
            let Value::Object(mut fields) = wire else {
                return Err(diagnostic("Serialization", &at).into());
            };
            fields.remove("schema_version");
            let source = yaml_serde::to_string(&Canonical {
                schema_version: 2,
                fields,
            })
            .map_err(|_| diagnostic("Serialization", &at))?;
            if source.len() > yaml::LIMIT {
                return Err(at
                    .error(
                        "DocumentTooLarge",
                        "Canonical YAML exceeds 2 MiB",
                        "Reduce the document size.",
                    )
                    .into());
            }
            Ok(source)
        }
    }
}

#[derive(Clone, Serialize)]
pub struct MultiDocument {
    #[serde(flatten)]
    source: Source<Step>,
    #[serde(skip)]
    origin: Option<Box<SourceLocation>>,
    #[cfg(feature = "http")]
    #[serde(skip)]
    linked_apis: BTreeMap<String, http::Api>,
    #[serde(skip)]
    assembled: bool,
    #[serde(skip)]
    definitions: Vec<MultiDocument>,
    #[serde(skip_serializing_if = "Layout::is_empty")]
    pub editor: Layout,
}
impl<'de> Deserialize<'de> for MultiDocument {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut tree = Value::deserialize(d)?;
        if tree.get("schema_version").and_then(Value::as_u64) != Some(2) {
            return Err(D::Error::custom("expected schema_version 2"));
        }
        Self::parse(&mut tree).map_err(D::Error::custom)
    }
}
impl Layout {
    fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Source<S> {
    schema_version: u8,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    imports: BTreeMap<String, modules::Import>,
    #[cfg(feature = "http")]
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    apis: Option<BTreeMap<String, http::Api>>,
    #[cfg(feature = "sql")]
    #[serde(
        default,
        deserialize_with = "present",
        serialize_with = "sql::wire::catalog",
        skip_serializing_if = "Option::is_none"
    )]
    datasources: Option<BTreeMap<String, sql_flow::DatasourceProfileSpec>>,
    flow: Flow<S>,
}
/// An optional wire field may be omitted. A supplied field must have its declared type.
pub(super) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, bound(deserialize = "S: Deserialize<'de>"))]
struct Flow<S> {
    name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<Input>,
    steps: Vec<S>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    outputs: Vec<Output>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    finally: Option<Cleanup<S>>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cleanup<S> {
    steps: Vec<S>,
    #[serde(default = "cleanup_timeout")]
    timeout_ms: u64,
    #[serde(default = "cleanup_steps")]
    max_steps: usize,
}
fn cleanup_timeout() -> u64 {
    5_000
}
fn cleanup_steps() -> usize {
    1_000
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    name: String,
    #[serde(
        rename = "type",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    value_type: Option<core::ValueType>,
    #[serde(
        default,
        deserialize_with = "input_default",
        serialize_with = "write_default",
        skip_serializing_if = "Option::is_none"
    )]
    default: Option<FlowValue>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sensitive: bool,
}
fn write_default<S: Serializer>(v: &Option<FlowValue>, s: S) -> Result<S::Ok, S::Error> {
    let Some(v) = v else {
        return s.serialize_none();
    };
    let literal = v.to_json();
    if *v == FlowValue::from_json(literal.clone()) {
        if literal
            .as_object()
            .is_some_and(|m| m.len() == 1 && (m.contains_key("literal") || m.contains_key("typed")))
        {
            serde_json::json!({"literal":literal}).serialize(s)
        } else {
            literal.serialize(s)
        }
    } else {
        serde_json::json!({"typed":v.to_typed_json()}).serialize(s)
    }
}
fn input_default<'de, D: Deserializer<'de>>(d: D) -> Result<Option<FlowValue>, D::Error> {
    input_value(Value::deserialize(d)?)
        .map(Some)
        .map_err(D::Error::custom)
}
/// Decode a v2 input default or session override. Ordinary JSON stays literal;
/// a singleton typed wrapper uses the kernel's lossless representation.
pub fn input_value(mut value: Value) -> Result<FlowValue, String> {
    if let Some(map) = value.as_object_mut().filter(|m| m.len() == 1) {
        if let Some(typed) = map.remove("typed") {
            return FlowValue::from_typed_json(typed);
        }
        if let Some(literal) = map.remove("literal") {
            return Ok(FlowValue::from_json(literal));
        }
    }
    Ok(FlowValue::from_json(value))
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Output {
    name: String,
    #[serde(
        rename = "type",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    value_type: Option<core::ValueType>,
    value: Expr,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Precondition {
    condition: Condition,
    reason: String,
}

#[derive(Clone, Serialize)]
struct Step {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    when: Option<Condition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    precondition: Option<Precondition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    known_issue: Option<core::KnownIssue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finally: Option<Cleanup<Step>>,
    #[serde(flatten)]
    action: Action,
}
#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Action {
    Subflow {
        module: String,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        bindings: BTreeMap<String, Expr>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        resources: BTreeMap<String, String>,
        #[serde(skip)]
        resolved: Option<Box<MultiDocument>>,
    },
    Assert {
        condition: Condition,
    },
    Group {
        steps: Vec<Step>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        exports: Vec<Output>,
    },
    #[cfg(feature = "http")]
    Http(Box<http::Http>),
    #[cfg(feature = "sql")]
    Sql(Box<sql::Query>),
    #[cfg(feature = "sql")]
    SqlTransaction(
        #[serde(serialize_with = "sql::wire::Transaction::serialize")]
        sql_flow::TransactionStepDefinition,
    ),
    IterationOutcome {},
    ForEach {
        #[serde(flatten)]
        fields: ForEach,
        steps: Vec<Step>,
    },
    RepeatUntil {
        #[serde(flatten)]
        fields: Box<RepeatUntil>,
        steps: Vec<Step>,
    },
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ForEach {
    items: Expr,
    #[serde(rename = "as")]
    item: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    index_as: Option<String>,
    max_iterations: usize,
    #[serde(default, skip_serializing_if = "Policy::fail_fast")]
    on_error: Policy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exports: Vec<Collection>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RepeatUntil {
    max_iterations: usize,
    interval_ms: u64,
    timeout_ms: u64,
    until: Condition,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    fail_when: Option<Condition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    carry: Vec<Carry>,
}
#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
enum Policy {
    #[default]
    FailFast,
    Continue,
}
impl Policy {
    fn fail_fast(&self) -> bool {
        matches!(self, Self::FailFast)
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Collection {
    name: String,
    collect: StepRef,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Carry {
    name: String,
    initial: Expr,
    from: StepRef,
}

fn disabled(subject: &str, at: &Location) -> FlowProblem {
    at.error(
        "DomainDisabled",
        &format!("{subject} is disabled"),
        "Use a domain enabled on this host.",
    )
    .into()
}

fn parse_steps(steps: Vec<Value>, at: &Location) -> Result<Vec<Step>, FlowProblem> {
    steps
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            let mut loc = at.child(&format!("[{i}]"));
            loc.step_id = value.get("id").and_then(Value::as_str).and_then(safe_id);
            parse_step(value, &loc)
        })
        .collect()
}
fn parse_cleanup(source: Cleanup<Value>, at: &Location) -> Result<Cleanup<Step>, FlowProblem> {
    Ok(Cleanup {
        steps: parse_steps(source.steps, &at.child("steps"))?,
        timeout_ms: source.timeout_ms,
        max_steps: source.max_steps,
    })
}

fn parse_step(value: Value, at: &Location) -> Result<Step, FlowProblem> {
    #[derive(Deserialize)]
    struct Draft {
        id: String,
        #[serde(default, deserialize_with = "present")]
        name: Option<String>,
        #[serde(default, deserialize_with = "present")]
        when: Option<Condition>,
        #[serde(default, deserialize_with = "present")]
        precondition: Option<Precondition>,
        #[serde(default, deserialize_with = "present")]
        known_issue: Option<core::KnownIssue>,
        #[serde(default, deserialize_with = "present")]
        finally: Option<Cleanup<Value>>,
        kind: String,
        #[serde(flatten)]
        fields: serde_json::Map<String, Value>,
    }
    let Draft {
        id,
        name,
        when,
        precondition,
        known_issue,
        finally,
        kind,
        mut fields,
    } = decode(value, at)?;
    let action = match kind.as_str() {
        "subflow" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Fields {
                module: String,
                #[serde(default)]
                bindings: BTreeMap<String, Expr>,
                #[serde(default)]
                resources: BTreeMap<String, String>,
            }
            let Fields {
                module,
                bindings,
                resources,
            } = decode(Value::Object(fields), at)?;
            Action::Subflow {
                module,
                bindings,
                resources,
                resolved: None,
            }
        }
        "assert" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Fields {
                condition: Condition,
            }
            let Fields { condition } = decode(Value::Object(fields), at)?;
            Action::Assert { condition }
        }
        #[cfg(feature = "http")]
        "http" => Action::Http(Box::new(http::Http::parse(fields, at)?)),
        #[cfg(not(feature = "http"))]
        "http" => return Err(disabled("HTTP domain", &at.child("kind"))),
        #[cfg(feature = "sql")]
        "sql" => Action::Sql(Box::new(sql::Query::parse(fields, at)?)),
        #[cfg(feature = "sql")]
        "sql_transaction" => Action::SqlTransaction(decode(Value::Object(fields), at)?),
        #[cfg(not(feature = "sql"))]
        "sql" | "sql_transaction" => return Err(disabled("SQL domain", &at.child("kind"))),
        "group" | "for_each" | "repeat_until" => {
            let children = fields
                .remove("steps")
                .ok_or_else(|| diagnostic("MissingField", &at.child("steps")))?;
            let steps = parse_steps(decode(children, &at.child("steps"))?, &at.child("steps"))?;
            if kind == "group" {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Fields {
                    #[serde(default)]
                    exports: Vec<Output>,
                }
                let Fields { exports } = decode(Value::Object(fields), at)?;
                Action::Group { steps, exports }
            } else if kind == "for_each" {
                Action::ForEach {
                    fields: decode(Value::Object(fields), at)?,
                    steps,
                }
            } else {
                Action::RepeatUntil {
                    fields: decode(Value::Object(fields), at)?,
                    steps,
                }
            }
        }
        "iteration_outcome" => {
            if let Some(key) = fields.keys().next() {
                return Err(diagnostic(
                    "UnknownField",
                    &at.child(safe_id(key).as_deref().unwrap_or("[key]")),
                )
                .into());
            }
            Action::IterationOutcome {}
        }
        _ => return Err(diagnostic("UnknownStepKind", &at.child("kind")).into()),
    };
    Ok(Step {
        id,
        name,
        when,
        precondition,
        known_issue,
        finally: finally
            .map(|c| parse_cleanup(c, &at.child("finally")))
            .transpose()?,
        action,
    })
}

impl MultiDocument {
    fn parse(tree: &mut Value) -> Result<Self, FlowProblem> {
        let root = Location::at("$");
        let fields = tree
            .as_object_mut()
            .ok_or_else(|| diagnostic("Schema", &root))?;
        let editor = fields
            .remove("editor")
            .map(|v| decode(v, &root.child("editor")))
            .transpose()?
            .unwrap_or_default();
        #[cfg(not(feature = "http"))]
        if fields.contains_key("apis") {
            return Err(disabled("HTTP catalog", &root.child("apis")));
        }
        #[cfg(not(feature = "sql"))]
        if fields.contains_key("datasources") {
            return Err(disabled("SQL catalog", &root.child("datasources")));
        }
        let raw: Source<Value> = decode(tree.take(), &root)?;
        let Flow {
            name,
            inputs,
            outputs,
            steps,
            finally,
        } = raw.flow;
        let steps = parse_steps(steps, &Location::at("flow.steps"))?;
        Ok(Self {
            editor,
            origin: None,
            #[cfg(feature = "http")]
            linked_apis: BTreeMap::new(),
            assembled: false,
            definitions: Vec::new(),
            source: Source {
                schema_version: raw.schema_version,
                imports: raw.imports,
                #[cfg(feature = "http")]
                apis: raw.apis,
                #[cfg(feature = "sql")]
                datasources: raw.datasources,
                flow: Flow {
                    name,
                    inputs,
                    outputs,
                    steps,
                    finally: finally
                        .map(|c| parse_cleanup(c, &Location::at("flow.finally")))
                        .transpose()?,
                },
            },
        })
    }
}
