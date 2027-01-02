use super::{
    diagnostic::{decode, diagnostic, from_core, safe_id},
    expr::Expr,
    runtime::HttpSession,
    FlowDiagnosticLocation as Location, FlowProblem,
};
use common_flow as core;
use core::{
    DomainStep, FlowOutputs, FlowValue, FlowValueKind, Reads, StepContract, StepError,
    ValueReference,
};
use futures::future::BoxFuture;
use http_flow::{
    protocol::{self, CompiledCheck, JsonPath},
    ExpectedError, HttpEvent,
};
use postman_http::{
    request::{HttpMethod, RedirectPolicy, Request, RequestBody, RequestOptions},
    HttpError, HttpResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Api {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parameters: Vec<String>,
    request: Template,
}
/// Field of a parsed HTTP file, indexed in source order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HttpFileField {
    Url,
    HeaderName(usize),
    HeaderValue(usize),
    Body,
    Check(usize),
}

impl HttpFileField {
    fn binding(self) -> String {
        match self {
            Self::Url => "url".into(),
            Self::HeaderName(i) => format!("header_{i}_name"),
            Self::HeaderValue(i) => format!("header_{i}_value"),
            Self::Body => "body".into(),
            Self::Check(i) => format!("check_{i}"),
        }
    }
}

/// Maximum interpolated bytes per plain HTTP request.
pub const MAX_HTTP_FILE_BYTES: usize = 16 * 1024 * 1024;

/// One plain HTTP request. Ranges refer to parts of the flattened template,
/// so built-ins and captures are resolved only once, including within secrets.
pub struct HttpFileStep {
    pub line: usize,
    pub request: http_flow::HttpStepDefinition,
    pub sensitive_parts: BTreeMap<HttpFileField, Vec<Range<usize>>>,
}

#[derive(Serialize)]
pub(super) struct Http {
    // Host-only bindings for computed credentials in plain HTTP files.
    #[serde(skip)]
    pub(super) file_secrets: Option<BTreeMap<HttpFileField, Vec<Range<usize>>>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    checks: Vec<Check>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exports: Vec<Export>,
    #[serde(flatten)]
    source: Source,
}
#[derive(Serialize)]
#[serde(untagged)]
enum Source {
    Inline(Box<Template>),
    Api(Call),
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Call {
    api: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    bindings: BTreeMap<String, Expr>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Template {
    #[serde(serialize_with = "uppercase_method")]
    method: String,
    url: Expr,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<Header>,
    #[serde(default, skip_serializing_if = "Body::is_none")]
    body: Body,
    #[serde(
        default,
        deserialize_with = "super::document::present",
        skip_serializing_if = "Option::is_none"
    )]
    auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "Options::is_empty")]
    options: Options,
}
fn uppercase_method<S: serde::Serializer>(method: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&method.to_ascii_uppercase())
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Header {
    name: Expr,
    value: Expr,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Body {
    None {},
    Json { value: Expr },
    JsonTemplate { value: Expr },
    Raw { value: Expr },
    File { value: Expr },
    UrlEncoded { value: Expr },
}
impl Body {
    fn is_none(&self) -> bool {
        matches!(self, Self::None {})
    }
}
impl Default for Body {
    fn default() -> Self {
        Self::None {}
    }
}
#[derive(Clone, Copy)]
enum BodyKind {
    None,
    Json,
    JsonTemplate,
    Raw,
    File,
    UrlEncoded,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Auth {
    HmacSha256 {
        secret: Expr,
        #[serde(default = "signature")]
        param: String,
    },
}
fn signature() -> String {
    "signature".into()
}
#[derive(Clone, Copy, Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Options {
    #[serde(
        default,
        deserialize_with = "super::document::present",
        skip_serializing_if = "Option::is_none"
    )]
    timeout_ms: Option<u64>,
    #[serde(
        default,
        deserialize_with = "super::document::present",
        skip_serializing_if = "Option::is_none"
    )]
    redirect_policy: Option<Redirect>,
    #[serde(
        default,
        deserialize_with = "super::document::present",
        skip_serializing_if = "Option::is_none"
    )]
    max_redirect_hops: Option<u32>,
}
impl Options {
    fn is_empty(&self) -> bool {
        self.timeout_ms.is_none()
            && self.redirect_policy.is_none()
            && self.max_redirect_hops.is_none()
    }
}
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Redirect {
    Follow,
    DoNotFollow,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Check {
    Status { equals: u16 },
    Redirects { equals: usize },
    Error { equals: ExpectedError },
    HeaderExists { name: String },
    HeaderContains { name: String, equals: Expr },
    BodyContains { equals: Expr },
    Jsonpath { path: String, equals: Expr },
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Export {
    name: String,
    path: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    sensitive: bool,
}

struct Domain {
    reads: Reads,
    executor: Arc<Executable>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum JsonPolicy {
    Flow,
    PlainHttp,
}
impl JsonPolicy {
    fn reference(self, expr: Expr) -> ValueReference {
        match self {
            Self::Flow => expr.into_ref(),
            Self::PlainHttp => expr.http_reference(),
        }
    }
    fn project(self, value: &FlowValue) -> Value {
        match self {
            Self::Flow => wire_value(value),
            Self::PlainHttp => value.to_plain_json(),
        }
    }
    fn text(self, value: &FlowValue) -> String {
        match self.project(value) {
            Value::String(s) => s,
            v => v.to_string(),
        }
    }
}

enum Interpolation {
    PrivateValue,
    Concat(Vec<Range<usize>>),
}

struct Executable {
    json: JsonPolicy,
    interpolations: BTreeMap<String, Interpolation>,
    id: String,
    method: HttpMethod,
    body: BodyKind,
    headers: usize,
    signature_param: Option<String>,
    options: Options,
    checks: Vec<CompiledCheck<(), ()>>,
    exports: BTreeMap<String, (JsonPath, bool)>,
}
impl DomainStep for Domain {
    fn compile(&self, _: &core::DiagnosticLocation) -> Result<StepContract, Vec<core::Diagnostic>> {
        Ok(StepContract {
            reads: self.reads.clone(),
            writes: self
                .executor
                .exports
                .iter()
                .map(|(name, (_, sensitive))| {
                    (
                        name.clone(),
                        core::OutputSpec {
                            sensitive: *sensitive,
                        },
                    )
                })
                .collect(),
            executor: self.executor.clone(),
        })
    }
}

pub(super) fn read_field(read: &str, api_call: bool) -> Option<String> {
    if let Some(i) = read.strip_prefix("check_") {
        return Some(format!("checks[{i}].equals"));
    }
    if api_call {
        return Some("bindings".into());
    }
    if let Some((i, part)) = read.strip_prefix("header_").and_then(|s| s.split_once('_')) {
        return Some(format!("headers[{i}].{part}"));
    }
    match read {
        "url" => Some("url".into()),
        "body" => Some("body.value".into()),
        "hmac_key" => Some("auth.secret".into()),
        _ => None,
    }
}

pub(super) fn validate_apis(apis: &BTreeMap<String, Api>) -> Result<(), FlowProblem> {
    // Compile unused entries too, in their own parameter scope.
    for (id, api) in apis {
        let mut at = Location::at("apis").child(safe_id(id).as_deref().unwrap_or("[key]"));
        at.api_id = safe_id(id);
        http_flow::validate_definition_name(id).map_err(|_| diagnostic("InvalidName", &at))?;
        let domain = Http {
            file_secrets: None,
            source: Source::Inline(Box::new(api.request.clone())),
            checks: vec![],
            exports: vec![],
        }
        .compile(id, apis, &at.child("request"))?;
        let mut definition = core::FlowDefinition::new(id);
        definition.inputs = api
            .parameters
            .iter()
            .map(core::FlowInputSpec::required)
            .collect();
        definition.steps.push(core::StepDefinition::new(
            id,
            core::StepAction::Domain(domain),
        ));
        core::compile_flow(&definition, &Default::default()).map_err(|e| {
            let original = &e[0];
            let mut d = from_core(original);
            d.location = if original.location.field.starts_with("flow.inputs") {
                at.child("parameters")
            } else {
                at.child("request").child(
                    original
                        .location
                        .field
                        .split_once(".reads.")
                        .and_then(|(_, key)| read_field(key, false))
                        .as_deref()
                        .unwrap_or(""),
                )
            };
            d
        })?;
    }
    Ok(())
}
impl Http {
    pub(super) fn parse(
        mut fields: Map<String, Value>,
        at: &Location,
    ) -> Result<Self, FlowProblem> {
        let checks = fields
            .remove("checks")
            .map(|v| decode(v, &at.child("checks")))
            .transpose()?
            .unwrap_or_default();
        let exports = fields
            .remove("exports")
            .map(|v| decode(v, &at.child("exports")))
            .transpose()?
            .unwrap_or_default();
        let source = if fields.contains_key("api") {
            Source::Api(decode(Value::Object(fields), at)?)
        } else {
            Source::Inline(Box::new(decode(Value::Object(fields), at)?))
        };
        Ok(Self {
            file_secrets: None,
            checks,
            exports,
            source,
        })
    }
    pub(super) fn is_call(&self) -> bool {
        matches!(self.source, Source::Api(_))
    }
    pub(super) fn status_checks(&self) -> Vec<Option<u16>> {
        self.checks
            .iter()
            .map(|check| match check {
                Check::Status { equals } => Some(*equals),
                _ => None,
            })
            .collect()
    }
    pub(super) fn inspection(&self) -> (&'static str, usize, Vec<String>) {
        (
            match self.source {
                Source::Inline(_) => "http",
                Source::Api(_) => "api",
            },
            self.checks.len(),
            self.exports.iter().map(|e| e.name.clone()).collect(),
        )
    }
    pub(super) fn compile(
        self,
        id: &str,
        apis: &BTreeMap<String, Api>,
        at: &Location,
    ) -> Result<Arc<dyn DomainStep>, FlowProblem> {
        let (template, bindings) = match self.source {
            Source::Inline(t) => (*t, None),
            Source::Api(call) => {
                let api = apis
                    .get(&call.api)
                    .ok_or_else(|| diagnostic("UnknownApi", &at.child("api")))?;
                if api.parameters.iter().collect::<BTreeSet<_>>() != call.bindings.keys().collect()
                {
                    return Err(diagnostic("HttpBindings", &at.child("bindings")).into());
                }
                (
                    api.request.clone(),
                    Some(
                        call.bindings
                            .into_iter()
                            .map(|(k, v)| (k, v.into_ref()))
                            .collect::<BTreeMap<_, _>>(),
                    ),
                )
            }
        };
        let mut reads = Reads::new();
        let json = if self.file_secrets.is_some() {
            JsonPolicy::PlainHttp
        } else {
            JsonPolicy::Flow
        };
        let mut bind = |name: String, expr: ValueReference| {
            let v = match &bindings {
                None => expr,
                Some(b) => ValueReference::Scope {
                    bindings: b.clone(),
                    value: Box::new(expr),
                },
            };
            reads.insert(name, v);
        };
        let method = template.method.parse().map_err(|_| {
            at.child("method").error(
                "InvalidRequest",
                "Unsupported HTTP method",
                "Choose a method listed in the HTTP schema.",
            )
        })?;
        if let Body::JsonTemplate { value } = &template.body {
            let value = match &bindings {
                Some(bindings) => ValueReference::Scope {
                    bindings: bindings.clone(),
                    value: Box::new(value.clone().into_ref()),
                },
                None => json.reference(value.clone()),
            };
            if value
                .constant_value()
                .is_some_and(|value| serde_json::from_str::<Value>(&json.text(&value)).is_err())
            {
                let field = if bindings.is_some() {
                    "bindings"
                } else {
                    "body.value"
                };
                return Err(at
                    .child(field)
                    .error(
                        "InvalidRequest",
                        "literal JSON template is not valid JSON",
                        "Supply a valid JSON value or correct the template.",
                    )
                    .into());
            }
        }
        // URLs and text bodies are parsed again for inspection. Retain the
        // individual parts so a private query value cannot taint public fields.
        let mut interpolations = BTreeMap::new();
        let mut request_text = |name: &str, expr: Expr| {
            if json == JsonPolicy::Flow && expr.is_interpolation() {
                interpolations.insert(name.to_owned(), Interpolation::Concat(Vec::new()));
                expr.http_reference()
            } else {
                json.reference(expr)
            }
        };
        let url = request_text("url", template.url);
        if let ValueReference::Literal(value) = &url {
            if !matches!(value.value(), FlowValueKind::String(s) if !s.trim().is_empty()) {
                return Err(at
                    .child("url")
                    .error(
                        "InvalidRequest",
                        "Literal HTTP URL must be a nonempty string",
                        "Supply a URL or a URL expression.",
                    )
                    .into());
            }
        }
        bind(HttpFileField::Url.binding(), url);
        let headers = template.headers.len();
        for (i, h) in template.headers.into_iter().enumerate() {
            let name = json.reference(h.name);
            if let ValueReference::Literal(v) = &name {
                if !matches!(v.value(),FlowValueKind::String(s) if header_name(s)) {
                    return Err(diagnostic(
                        "InvalidHeader",
                        &at.child(&format!("headers[{i}].name")),
                    )
                    .into());
                }
            }
            bind(HttpFileField::HeaderName(i).binding(), name);
            bind(
                HttpFileField::HeaderValue(i).binding(),
                json.reference(h.value),
            );
        }
        let (body, body_expr) = match template.body {
            Body::None {} => (BodyKind::None, None),
            Body::Json { value } => (BodyKind::Json, Some(value)),
            Body::JsonTemplate { value } => (BodyKind::JsonTemplate, Some(value)),
            Body::Raw { value } => (BodyKind::Raw, Some(value)),
            Body::File { value } => (BodyKind::File, Some(value)),
            Body::UrlEncoded { value } => (BodyKind::UrlEncoded, Some(value)),
        };
        if let Some(value) = body_expr {
            bind(HttpFileField::Body.binding(), request_text("body", value));
        }
        let signature_param = if let Some(Auth::HmacSha256 { param, secret }) = template.auth {
            protocol::validate_signature_param(&param).map_err(|_| {
                at.child("auth.param").error(
                    "InvalidRequest",
                    "Invalid HMAC parameter name",
                    "Use a nonempty URL-unreserved parameter name.",
                )
            })?;
            if !matches!(body, BodyKind::None | BodyKind::UrlEncoded) {
                return Err(at
                    .child("body")
                    .error(
                        "InvalidRequest",
                        "HMAC requires an empty or url_encoded body",
                        "Use body kind none or url_encoded with HMAC signing.",
                    )
                    .into());
            }
            bind("hmac_key".into(), secret.into_ref());
            Some(param)
        } else {
            None
        };
        let mut checks = Vec::new();
        for (i, c) in self.checks.into_iter().enumerate() {
            let at = at.child(&format!("checks[{i}]"));
            let (check, expected) = match c {
                Check::Status { equals } => {
                    http_flow::validate_response_status(equals).map_err(|_| {
                        at.child("equals").error(
                            "InvalidStatus",
                            "Invalid HTTP response status",
                            "Choose a status between 100 and 599.",
                        )
                    })?;
                    (CompiledCheck::Status(equals), None)
                }
                Check::Redirects { equals } => (CompiledCheck::Redirects(equals), None),
                Check::Error { equals } => (CompiledCheck::Error(equals), None),
                Check::HeaderExists { name } => {
                    if !header_name(&name) {
                        return Err(diagnostic("InvalidHeader", &at.child("name")).into());
                    }
                    (CompiledCheck::HeaderExists { name }, None)
                }
                Check::HeaderContains { name, equals } => {
                    if !header_name(&name) {
                        return Err(diagnostic("InvalidHeader", &at.child("name")).into());
                    }
                    (
                        CompiledCheck::HeaderContains { name, expected: () },
                        Some(equals),
                    )
                }
                Check::BodyContains { equals } => {
                    (CompiledCheck::BodyContains { expected: () }, Some(equals))
                }
                Check::Jsonpath { path, equals } => (
                    CompiledCheck::JsonValue {
                        path: JsonPath::compile(&path)
                            .map_err(|_| diagnostic("InvalidJsonPath", &at.child("path")))?,
                        expected: (),
                    },
                    Some(equals),
                ),
            };
            if let Some(value) = expected {
                reads.insert(HttpFileField::Check(i).binding(), json.reference(value));
            }
            checks.push(check);
        }
        if let Some(secrets) = self.file_secrets {
            for (field, ranges) in secrets {
                let name = field.binding();
                let interpolation = match reads.get(&name) {
                    Some(ValueReference::Array(parts))
                        if ranges.iter().all(|r| !r.is_empty() && r.end <= parts.len()) =>
                    {
                        Interpolation::Concat(ranges)
                    }
                    Some(_) if ranges.iter().all(|r| *r == (0..1)) => Interpolation::PrivateValue,
                    _ => return Err(diagnostic("InvalidRequest", at).into()),
                };
                interpolations.insert(name, interpolation);
            }
            for (name, expr) in &reads {
                if matches!(expr, ValueReference::Array(_)) {
                    interpolations
                        .entry(name.clone())
                        .or_insert_with(|| Interpolation::Concat(vec![]));
                }
            }
        }
        let mut exports = BTreeMap::new();
        for (i, e) in self.exports.into_iter().enumerate() {
            let at = at.child(&format!("exports[{i}]"));
            let path = JsonPath::compile(&e.path)
                .map_err(|_| diagnostic("InvalidJsonPath", &at.child("path")))?;
            if exports.insert(e.name, (path, e.sensitive)).is_some() {
                return Err(diagnostic("DuplicateName", &at.child("name")).into());
            }
        }
        Ok(Arc::new(Domain {
            reads,
            executor: Arc::new(Executable {
                json,
                interpolations,
                id: id.into(),
                method,
                headers,
                body,
                signature_param,
                options: template.options,
                checks,
                exports,
            }),
        }))
    }
}

fn header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&b))
}

pub(super) fn wire_value(v: &FlowValue) -> Value {
    match v.value() {
        FlowValueKind::Decimal(n) => Value::String(n.to_string()),
        FlowValueKind::Int(n) => i64::try_from(*n)
            .map(Value::from)
            .or_else(|_| u64::try_from(*n).map(Value::from))
            .unwrap_or_else(|_| Value::String(n.to_string())),
        FlowValueKind::Timestamp { value, .. } => Value::String(value.to_rfc3339()),
        FlowValueKind::Object(m) => {
            Value::Object(m.iter().map(|(k, v)| (k.clone(), wire_value(v))).collect())
        }
        FlowValueKind::Array(a) => Value::Array(a.iter().map(wire_value).collect()),
        _ => v.to_json(),
    }
}
// Request encoding turns Decimal into strings; JSON assertions must retain the
// number/string distinction and compare numbers without an f64 round-trip.
fn json_matches(actual: &Value, expected: &FlowValue) -> bool {
    match expected.value() {
        FlowValueKind::Int(_) | FlowValueKind::Decimal(_) => {
            if !actual.is_number() {
                return false;
            }
            let actual = FlowValue::from_json(actual.clone());
            match (actual.value(), expected.value()) {
                (FlowValueKind::Int(a), FlowValueKind::Int(b)) => a == b,
                (FlowValueKind::Decimal(a), FlowValueKind::Decimal(b)) => a == b,
                (FlowValueKind::Int(a), FlowValueKind::Decimal(b)) => b.cmp(&(*a).into()).is_eq(),
                (FlowValueKind::Decimal(a), FlowValueKind::Int(b)) => a.cmp(&(*b).into()).is_eq(),
                _ => false,
            }
        }
        FlowValueKind::Array(expected) => actual.as_array().is_some_and(|actual| {
            actual.len() == expected.len()
                && actual.iter().zip(expected).all(|(a, b)| json_matches(a, b))
        }),
        FlowValueKind::Object(expected) => actual.as_object().is_some_and(|actual| {
            actual.len() == expected.len()
                && expected.iter().all(|(name, value)| {
                    actual
                        .get(name)
                        .is_some_and(|actual| json_matches(actual, value))
                })
        }),
        _ => actual == &wire_value(expected),
    }
}
impl Executable {
    // A complete capture keeps its type. Concatenations arrive as arrays of
    // evaluated parts, distinct from an array returned by a single capture.
    fn interpolate<'a>(
        &self,
        inputs: &'a core::FlowInputs,
        inspector: &mut protocol::HttpInspector,
    ) -> Result<Cow<'a, core::FlowInputs>, StepError> {
        let mut rendered = Cow::Borrowed(inputs);
        let mut remaining = MAX_HTTP_FILE_BYTES;
        let mut charge = |bytes| {
            remaining = remaining
                .checked_sub(bytes)
                .ok_or_else(|| StepError::new("HttpRequest", "expanded request exceeds 16 MiB"))?;
            Ok::<_, StepError>(())
        };
        // Captures and generated values were unknown at parse time. Include
        // complete fields as well as repeated parts in one request budget.
        if self.json == JsonPolicy::PlainHttp {
            for (name, value) in inputs {
                if !matches!(
                    self.interpolations.get(name),
                    Some(Interpolation::Concat(_))
                ) {
                    charge(match value.value() {
                        FlowValueKind::String(s) => s.len(),
                        _ => self.json.text(value).len(),
                    })?;
                }
            }
        }
        for (name, interpolation) in &self.interpolations {
            let Some(value) = inputs.get(name) else {
                // A later binding failed. Inspect only completed reads.
                continue;
            };
            let (Interpolation::Concat(ranges), FlowValueKind::Array(parts)) =
                (interpolation, value.value())
            else {
                rendered
                    .to_mut()
                    .insert(name.clone(), value.clone().sensitive());
                continue;
            };
            let mut text = String::new();
            let mut offsets = Vec::with_capacity(parts.len() + 1);
            for part in parts {
                offsets.push(text.len());
                if part.is_sensitive() {
                    observe_flow_value(inspector, "", part);
                }
                let fragment = match self.json {
                    JsonPolicy::Flow => part.as_text(),
                    JsonPolicy::PlainHttp => self.json.text(part),
                };
                if self.json == JsonPolicy::PlainHttp {
                    charge(fragment.len())?;
                }
                text.push_str(&fragment);
            }
            offsets.push(text.len());
            for range in ranges {
                let secret = &text[offsets[range.start]..offsets[range.end]];
                inspector.observe(&Value::from(secret), true);
            }
            let mut field = FlowValue::from(text);
            if value.is_whole_sensitive() || ranges.contains(&(0..parts.len())) {
                field = field.sensitive();
            }
            rendered.to_mut().insert(name.clone(), field);
        }
        Ok(rendered)
    }

    // Also used to discover aliases from the resolved prefix of a failed
    // binding set. Only a complete set proceeds to validation and signing.
    fn render(
        &self,
        inputs: &core::FlowInputs,
        inspector: &mut protocol::HttpInspector,
    ) -> Request {
        for (name, value) in inputs {
            observe_flow_value(inspector, name, value);
        }
        let text = |name: &str| inputs.get(name).map(|value| self.json.text(value));
        let mut request = Request::new(self.method, text("url").unwrap_or_default());
        for i in 0..self.headers {
            if let (Some(name), Some(value)) = (
                text(&format!("header_{i}_name")),
                text(&format!("header_{i}_value")),
            ) {
                request.add_header(name, value);
            }
        }
        if let Some(body) = inputs.get("body") {
            request.body = match self.body {
                BodyKind::None => RequestBody::None,
                BodyKind::Json => RequestBody::Json(self.json.project(body).to_string()),
                BodyKind::JsonTemplate => RequestBody::Json(self.json.text(body)),
                BodyKind::File => RequestBody::File(self.json.text(body).into()),
                BodyKind::Raw => RequestBody::Raw(self.json.text(body)),
                BodyKind::UrlEncoded => RequestBody::UrlEncoded(self.json.text(body)),
            };
        }
        request
    }

    fn prepare(
        &self,
        inputs: &core::FlowInputs,
        inspector: &mut protocol::HttpInspector,
        retain_originals: bool,
    ) -> Result<(Request, http_flow::InspectionValue), StepError> {
        let mut request = self.render(inputs, inspector);
        // Discover credentials under their rendered header names, and in the
        // URL and body, even if validation or signing prevents an exchange.
        let inspect = |inspector: &mut protocol::HttpInspector, request: &Request| {
            // Protect the exact transmitted spelling too, including any
            // signature or encoding added after the expression resolved.
            if inputs["url"].is_whole_sensitive() {
                inspector.observe(&Value::from(request.url.as_str()), true);
            }
            if inputs.get("body").is_some_and(|v| {
                v.is_whole_sensitive() && !matches!(v.value(), FlowValueKind::Null)
            }) {
                if let Some(text) = request.body.as_text() {
                    inspector.observe(&Value::from(text), true);
                }
            }
            if retain_originals {
                inspector.request_for_local_inspection(request)
            } else {
                inspector.request(request)
            }
        };
        let mut inspection = inspect(inspector, &request);
        if !request.is_valid() {
            return Err(StepError::new("HttpRequest", "empty rendered HTTP URL"));
        }
        if let (BodyKind::JsonTemplate, RequestBody::Json(body)) = (self.body, &request.body) {
            serde_json::from_str::<Value>(body)
                .map_err(|_| StepError::new("HttpRequest", "invalid rendered JSON body"))?;
        }
        if let Some(param) = &self.signature_param {
            protocol::sign_request(&mut request, &self.json.text(&inputs["hmac_key"]), param)
                .map_err(|_| StepError::new("HttpSigning", "could not sign HTTP request"))?;
            let encoded = request
                .body
                .as_text()
                .filter(|v| !v.is_empty())
                .and_then(|v| v.rsplit('&').next())
                .or_else(|| request.url.rsplit(['?', '&']).next());
            if let Some(value) = encoded
                .and_then(|v| v.split_once('='))
                .filter(|(k, _)| k == param)
                .map(|(_, v)| v)
            {
                inspector.observe(&Value::from(value), true);
            }

            inspection = inspect(inspector, &request);
        }
        Ok((request, inspection))
    }
    fn options(&self, mut options: RequestOptions, remaining: Option<u64>) -> RequestOptions {
        if let Some(p) = self.options.redirect_policy {
            options.redirect_policy = match p {
                Redirect::Follow => RedirectPolicy::Follow,
                Redirect::DoNotFollow => RedirectPolicy::DoNotFollow,
            };
        }
        if let Some(n) = self.options.max_redirect_hops {
            options.max_redirect_hops = n;
        }
        options.timeout_ms = self.options.timeout_ms.or(options.timeout_ms);
        if let Some(ms) = remaining {
            options.timeout_ms = Some(
                options
                    .timeout_ms
                    .filter(|v| *v > 0)
                    .unwrap_or(u64::MAX)
                    .min(ms.max(1)),
            );
        }
        options
    }
    async fn checks(
        &self,
        session: &mut HttpSession,
        response: Result<&HttpResponse, &HttpError>,
        cx: &mut core::StepContext<'_>,
        inputs: &core::FlowInputs,
    ) -> Result<bool, StepError> {
        let mut passed = true;
        for (i, check) in self.checks.iter().enumerate() {
            let result = match (response, check) {
                (Ok(r), CompiledCheck::JsonValue { path, .. }) if self.json == JsonPolicy::Flow => {
                    protocol::evaluate_json_check(path, r, || {
                        let expected = &inputs[&format!("check_{i}")];
                        Ok(move |actual: &Value| json_matches(actual, expected))
                    })
                }
                (Ok(r), _) => protocol::evaluate_check(check, r, || {
                    Ok(self.json.project(&inputs[&format!("check_{i}")]))
                }),
                (Err(e), _) => protocol::evaluate_error_check(check, e),
            };
            passed &= result.success;
            session
                .emit(HttpEvent::CheckFinished {
                    step_id: self.id.clone(),
                    check: cx.redact(&result.description),
                    inspection: protocol::inspect_check(check, response.ok()),
                    success: result.success,
                    message: result.message.map(|message| cx.redact(&message)),
                })
                .await?;
        }
        Ok(passed)
    }
}
pub(super) fn observe_flow_value(
    inspector: &mut protocol::HttpInspector,
    name: &str,
    value: &FlowValue,
) {
    // Discover credentials with their parent names intact (notably Bearer and
    // Cookie). Only explicit private nodes need additional registration.
    let whole = name == "hmac_key" || value.is_whole_sensitive();
    inspector.observe_named(name, &wire_value(value), whole);
    if !whole {
        observe_private_children(inspector, value);
    }
}

fn observe_private_children(inspector: &mut protocol::HttpInspector, value: &FlowValue) {
    if !value.is_sensitive() {
        return;
    }
    if value.is_whole_sensitive() {
        inspector.observe(&wire_value(value), true);
        return;
    }
    match value.value() {
        FlowValueKind::Object(fields) => {
            for field in fields.values() {
                observe_private_children(inspector, field);
            }
        }
        FlowValueKind::Array(items) => {
            for item in items {
                observe_private_children(inspector, item);
            }
        }
        _ => {}
    }
}

impl core::StepExecutor for Executable {
    fn on_binding_failure(&self, resolved: &core::FlowInputs, resources: &mut core::ResourceBag) {
        let Some(session) = resources.get_mut::<HttpSession>() else {
            return;
        };
        let mut inspector = session.inspector.lock().expect("HTTP inspection");
        let inputs = self
            .interpolate(resolved, &mut inspector)
            .unwrap_or(Cow::Borrowed(resolved));
        let partial = self.render(&inputs, &mut inspector);
        inspector.observe_request(&partial);
    }

    fn execute<'a>(
        &'a self,
        mut cx: core::StepContext<'a>,
    ) -> BoxFuture<'a, Result<FlowOutputs, StepError>> {
        Box::pin(async move {
            let mut session = cx
                .resources
                .get_mut::<HttpSession>()
                .ok_or_else(|| StepError::new("HttpSession", "missing HTTP run hooks"))?
                .clone();
            let (inputs, request, inspection) = {
                let mut inspector = session.inspector.lock().expect("HTTP inspection");
                let inputs = self.interpolate(cx.inputs, &mut inspector)?;
                let (request, inspection) =
                    self.prepare(&inputs, &mut inspector, session.retain_local_originals)?;
                (inputs, request, inspection)
            };
            session
                .emit(HttpEvent::RequestPrepared {
                    step_id: self.id.clone(),
                    inspection,
                })
                .await?;
            let options = self.options(session.options, cx.remaining_ms);
            let response = match session.request(request, options).await {
                Ok(r) => r,
                Err(e) => {
                    if self
                        .checks
                        .iter()
                        .any(|c| matches!(c, CompiledCheck::Error(_)))
                    {
                        let matched = self.checks(&mut session, Err(&e), &mut cx, &inputs).await?;
                        if matched && self.exports.is_empty() {
                            return Ok(FlowOutputs::new());
                        }
                    }
                    let mut failure = StepError::new(
                        "HttpTransport",
                        match e {
                            HttpError::Network(_) => "HTTP network error",
                            HttpError::Timeout { .. } => "HTTP timeout",
                            HttpError::Cancelled => "HTTP request cancelled",
                            HttpError::EmptyUrl => "HTTP URL is empty",
                            HttpError::InvalidRequest(_) => "HTTP invalid request",
                            HttpError::InvalidResponse(_) => "HTTP invalid response",
                            HttpError::ResponseTooLarge { .. } => "HTTP response too large",
                            HttpError::RedirectLimitExceeded { .. } => {
                                "HTTP redirect limit exceeded"
                            }
                        },
                    );
                    failure.kind = match e {
                        HttpError::Timeout { .. } => core::StepErrorKind::Timeout,
                        HttpError::Cancelled => core::StepErrorKind::Cancelled,
                        _ => core::StepErrorKind::Failure,
                    };
                    return Err(failure);
                }
            };
            let json = serde_json::from_str::<Value>(&response.body).ok();
            let (inspection, outputs) = {
                let mut inspector = session.inspector.lock().expect("HTTP inspection");
                if let Some(v) = &json {
                    inspector.observe(v, false);
                    for (name, (path, sensitive)) in &self.exports {
                        if let Ok(value) = path.resolve(v) {
                            inspector.observe_named(name, value, *sensitive);
                        }
                    }
                }
                let inspection = if session.retain_local_originals {
                    inspector.response_for_local_inspection(&response)
                } else {
                    inspector.response(&response)
                };
                let outputs = self
                    .exports
                    .iter()
                    .map(|(name, (path, sensitive))| {
                        let v = json
                            .as_ref()
                            .and_then(|r| path.resolve(r).ok())
                            .ok_or_else(|| {
                                StepError::new("HttpExport", "declared HTTP export is unavailable")
                            })?;
                        let sensitive = *sensitive || inspector.is_sensitive(name, v);
                        let value = FlowValue::from_json(v.clone());
                        let value = if sensitive { value.sensitive() } else { value };
                        Ok((name.clone(), value))
                    })
                    .collect::<Result<FlowOutputs, StepError>>();
                (inspection, outputs)
            };
            session
                .emit(HttpEvent::ResponseReceived {
                    step_id: self.id.clone(),
                    status: response.status,
                    elapsed_ms: response.elapsed_ms,
                    inspection,
                })
                .await?;
            if !self
                .checks(&mut session, Ok(&response), &mut cx, &inputs)
                .await?
            {
                return Err(StepError::new("HttpCheck", "HTTP response check failed"));
            }
            outputs
        })
    }
}
