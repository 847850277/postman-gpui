mod checks;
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
    protocol::{self, BoundedJsonPath, CompiledCheck},
    ExpectedError, FlowEvent,
};
use postman_http::{
    request::{HttpMethod, RedirectPolicy, Request, RequestBody, RequestOptions},
    HttpError, HttpResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Api {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parameters: Vec<String>,
    request: Template,
}
#[derive(Serialize)]
pub(super) struct Http {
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
    query: Vec<Header>,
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
    Json {
        value: Expr,
    },
    JsonTemplate {
        value: Expr,
    },
    Raw {
        value: Expr,
    },
    File {
        value: Expr,
    },
    UrlEncoded {
        #[serde(
            default,
            deserialize_with = "super::document::present",
            skip_serializing_if = "Option::is_none"
        )]
        value: Option<Expr>,
        #[serde(
            default,
            deserialize_with = "super::document::present",
            skip_serializing_if = "Option::is_none"
        )]
        fields: Option<Vec<Header>>,
    },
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
    Form(usize),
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
    Json(checks::Source),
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
struct Executable {
    id: String,
    method: HttpMethod,
    body: BodyKind,
    headers: usize,
    query: usize,
    signature_param: Option<String>,
    options: Options,
    checks: Vec<checks::Plan>,
    exports: BTreeMap<String, (BoundedJsonPath, bool)>,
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
    if let Some(i) = read.strip_prefix("json_check_") {
        return Some(format!("checks[{i}].expected"));
    }
    if let Some(i) = read.strip_prefix("check_") {
        return Some(format!("checks[{i}].equals"));
    }
    if api_call {
        return Some("bindings".into());
    }
    if let Some((i, part)) = read.strip_prefix("header_").and_then(|s| s.split_once('_')) {
        return Some(format!("headers[{i}].{part}"));
    }
    for (prefix, field) in [("query_", "query"), ("form_", "body.fields")] {
        if let Some((i, part)) = read.strip_prefix(prefix).and_then(|s| s.split_once('_')) {
            return Some(format!("{field}[{i}].{part}"));
        }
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
            checks,
            exports,
            source,
        })
    }
    pub(super) fn is_call(&self) -> bool {
        matches!(self.source, Source::Api(_))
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
                None => value.clone().into_ref(),
            };
            if value
                .constant_value()
                .is_some_and(|value| serde_json::from_str::<Value>(&text_value(&value)).is_err())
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
        let url = template.url.into_ref();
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
        bind("url".into(), url);
        let query = template.query.len();
        if query > 1000 {
            return Err(at
                .child("query")
                .error(
                    "InvalidRequest",
                    "Too many query parameters",
                    "Use at most 1000 ordered parameters.",
                )
                .into());
        }
        for (i, entry) in template.query.into_iter().enumerate() {
            bind(
                format!("query_{i}_name"),
                parameter(entry.name, core::UrlEncoding::Component),
            );
            bind(
                format!("query_{i}_value"),
                parameter(entry.value, core::UrlEncoding::Component),
            );
        }
        let headers = template.headers.len();
        for (i, h) in template.headers.into_iter().enumerate() {
            let name = h.name.into_ref();
            if let ValueReference::Literal(v) = &name {
                if !matches!(v.value(),FlowValueKind::String(s) if header_name(s)) {
                    return Err(diagnostic(
                        "InvalidHeader",
                        &at.child(&format!("headers[{i}].name")),
                    )
                    .into());
                }
            }
            bind(format!("header_{i}_name"), name);
            bind(format!("header_{i}_value"), h.value.into_ref());
        }
        let (body, body_expr) = match template.body {
            Body::None {} => (BodyKind::None, None),
            Body::Json { value } => (BodyKind::Json, Some(value)),
            Body::JsonTemplate { value } => (BodyKind::JsonTemplate, Some(value)),
            Body::Raw { value } => (BodyKind::Raw, Some(value)),
            Body::File { value } => (BodyKind::File, Some(value)),
            Body::UrlEncoded {
                value: Some(value),
                fields: None,
            } => (BodyKind::UrlEncoded, Some(value)),
            Body::UrlEncoded {
                value: None,
                fields: Some(fields),
            } => {
                let count = fields.len();
                if count > 1000 {
                    return Err(at
                        .child("body.fields")
                        .error(
                            "InvalidRequest",
                            "Too many form fields",
                            "Use at most 1000 ordered fields.",
                        )
                        .into());
                }
                for (i, entry) in fields.into_iter().enumerate() {
                    bind(
                        format!("form_{i}_name"),
                        parameter(entry.name, core::UrlEncoding::Form),
                    );
                    bind(
                        format!("form_{i}_value"),
                        parameter(entry.value, core::UrlEncoding::Form),
                    );
                }
                (BodyKind::Form(count), None)
            }
            Body::UrlEncoded { .. } => {
                return Err(at
                    .child("body")
                    .error(
                        "InvalidRequest",
                        "Ambiguous or missing url_encoded body",
                        "Provide exactly one of value or fields.",
                    )
                    .into())
            }
        };
        if let Some(value) = body_expr {
            bind("body".into(), value.into_ref());
        }
        let signature_param = if let Some(Auth::HmacSha256 { param, secret }) = template.auth {
            protocol::validate_signature_param(&param).map_err(|_| {
                at.child("auth.param").error(
                    "InvalidRequest",
                    "Invalid HMAC parameter name",
                    "Use a nonempty URL-unreserved parameter name.",
                )
            })?;
            if !matches!(
                body,
                BodyKind::None | BodyKind::UrlEncoded | BodyKind::Form(_)
            ) {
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
            use checks::Plan::{Equality, Json, Legacy};
            let (check, expected) = match c {
                Check::Json(source) => {
                    let (check, expected) = source.compile(&at)?;
                    (Json(check), expected)
                }
                Check::Status { equals } => {
                    http_flow::validate_response_status(equals).map_err(|_| {
                        at.child("equals").error(
                            "InvalidStatus",
                            "Invalid HTTP response status",
                            "Choose a status between 100 and 599.",
                        )
                    })?;
                    (Legacy(CompiledCheck::Status(equals)), None)
                }
                Check::Redirects { equals } => (Legacy(CompiledCheck::Redirects(equals)), None),
                Check::Error { equals } => (Legacy(CompiledCheck::Error(equals)), None),
                Check::HeaderExists { name } => {
                    if !header_name(&name) {
                        return Err(diagnostic("InvalidHeader", &at.child("name")).into());
                    }
                    (Legacy(CompiledCheck::HeaderExists { name }), None)
                }
                Check::HeaderContains { name, equals } => {
                    if !header_name(&name) {
                        return Err(diagnostic("InvalidHeader", &at.child("name")).into());
                    }
                    (
                        Legacy(CompiledCheck::HeaderContains { name, expected: () }),
                        Some(equals),
                    )
                }
                Check::BodyContains { equals } => (
                    Legacy(CompiledCheck::BodyContains { expected: () }),
                    Some(equals),
                ),
                Check::Jsonpath { path, equals } => (
                    Equality(
                        BoundedJsonPath::compile(&path)
                            .map_err(|_| diagnostic("InvalidJsonPath", &at.child("path")))?,
                    ),
                    Some(equals),
                ),
            };
            if let Some(value) = expected {
                reads.insert(check.read_name(i), value.into_ref());
            }
            checks.push(check);
        }
        let mut exports = BTreeMap::new();
        for (i, e) in self.exports.into_iter().enumerate() {
            let at = at.child(&format!("exports[{i}]"));
            let path = BoundedJsonPath::compile(&e.path)
                .map_err(|_| diagnostic("InvalidJsonPath", &at.child("path")))?;
            if exports.insert(e.name, (path, e.sensitive)).is_some() {
                return Err(diagnostic("DuplicateName", &at.child("name")).into());
            }
        }
        Ok(Arc::new(Domain {
            reads,
            executor: Arc::new(Executable {
                id: id.into(),
                method,
                headers,
                query,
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
fn text_value(v: &FlowValue) -> String {
    match wire_value(v) {
        Value::String(s) => s,
        v => v.to_string(),
    }
}
fn parameter(expr: Expr, mode: core::UrlEncoding) -> ValueReference {
    ValueReference::UrlEncode {
        value: Box::new(ValueReference::Convert {
            value: Box::new(expr.into_ref()),
            kind: core::ValueConversion::String,
        }),
        mode,
    }
}
fn pairs(inputs: &core::FlowInputs, prefix: &str, count: usize) -> Result<String, StepError> {
    let mut result = String::new();
    for i in 0..count {
        if i > 0 {
            result.push('&');
        }
        result.push_str(&text_value(&inputs[&format!("{prefix}_{i}_name")]));
        result.push('=');
        result.push_str(&text_value(&inputs[&format!("{prefix}_{i}_value")]));
        if result.len() > 4 * 1024 * 1024 {
            return Err(StepError::new(
                "HttpEncodingBudget",
                "encoded parameters exceed 4 MiB",
            ));
        }
    }
    Ok(result)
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
    fn prepare(&self, inputs: &core::FlowInputs) -> Result<Request, StepError> {
        let text = |name: &str| text_value(&inputs[name]);
        let mut url = text("url");
        if url.trim().is_empty() {
            return Err(StepError::new("HttpRequest", "empty rendered HTTP URL"));
        }
        if self.query > 0 {
            let parameters = pairs(inputs, "query", self.query)?;
            let (base, fragment) = url
                .split_once('#')
                .map_or((url.as_str(), None), |(b, f)| (b, Some(f)));
            let separator = if base.contains('?') {
                if base.ends_with(['?', '&']) {
                    ""
                } else {
                    "&"
                }
            } else {
                "?"
            };
            url = format!(
                "{base}{separator}{parameters}{}",
                fragment.map_or(String::new(), |f| format!("#{f}"))
            );
        }
        let mut r = Request::new(self.method, url);
        for i in 0..self.headers {
            r.add_header(
                text(&format!("header_{i}_name")),
                text(&format!("header_{i}_value")),
            );
        }
        r.body = match self.body {
            BodyKind::None => RequestBody::None,
            BodyKind::Json => RequestBody::Json(wire_value(&inputs["body"]).to_string()),
            BodyKind::JsonTemplate => {
                let body = text("body");
                serde_json::from_str::<Value>(&body)
                    .map_err(|_| StepError::new("HttpRequest", "invalid rendered JSON body"))?;
                RequestBody::Json(body)
            }
            BodyKind::File => RequestBody::File(text("body").into()),
            BodyKind::Raw => RequestBody::Raw(text("body")),
            BodyKind::UrlEncoded => RequestBody::UrlEncoded(text("body")),
            BodyKind::Form(count) => RequestBody::UrlEncoded(pairs(inputs, "form", count)?),
        };
        if matches!(self.body, BodyKind::Form(_))
            && !r
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            r.add_header("Content-Type", "application/x-www-form-urlencoded");
        }
        if let Some(param) = &self.signature_param {
            protocol::sign_request(&mut r, &text("hmac_key"), param)
                .map_err(|_| StepError::new("HttpSigning", "could not sign HTTP request"))?;
        }
        Ok(r)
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
    ) -> Result<Vec<String>, StepError> {
        let mut failed = Vec::new();
        for (i, check) in self.checks.iter().enumerate() {
            let result = check.evaluate(response, cx.inputs.get(&check.read_name(i)))?;
            if !result.success {
                failed.push(format!("checks[{i}]"));
            }
            session
                .emit(FlowEvent::CheckFinished {
                    step_id: self.id.clone(),
                    check: cx.redact(&result.description),
                    inspection: check.inspect(response.ok()),
                    success: result.success,
                    message: result.message.map(|message| cx.redact(&message)),
                })
                .await?;
        }
        Ok(failed)
    }
}
impl core::StepExecutor for Executable {
    fn assertion_contracts(&self) -> BTreeMap<String, String> {
        self.checks
            .iter()
            .enumerate()
            .filter(|(_, check)| !check.expected_error())
            .map(|(index, _)| (format!("checks[{index}]"), "HttpCheck".into()))
            .collect()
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
            let request = self.prepare(cx.inputs)?;
            let inspection = {
                let mut inspector = session.inspector.lock().expect("HTTP inspection");
                for (name, v) in cx.inputs {
                    inspector.observe(&wire_value(v), v.is_sensitive() || name == "hmac_key");
                }
                if let Some(param) = &self.signature_param {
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
                }
                if session.retain_local_originals {
                    inspector.request_for_local_inspection(&request)
                } else {
                    inspector.request(&request)
                }
            };
            session
                .emit(FlowEvent::RequestPrepared {
                    step_id: self.id.clone(),
                    inspection,
                })
                .await?;
            let options = self.options(session.options, cx.remaining_ms);
            let response = match session.request(request, options).await {
                Ok(r) => r,
                Err(e) => {
                    if self.checks.iter().any(checks::Plan::expected_error) {
                        let matched = self.checks(&mut session, Err(&e), &mut cx).await?;
                        if matched.is_empty() && self.exports.is_empty() {
                            return Ok(FlowOutputs::new());
                        }
                    }
                    let mut failure = StepError::new("HttpTransport", "HTTP transport failed");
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
                        if let Ok(Some(value)) = path.select(v) {
                            inspector.observe(&value, *sensitive || core::sensitive_name(name));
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
                            .and_then(|r| path.select(r).ok().flatten())
                            .ok_or_else(|| {
                                StepError::new("HttpExport", "declared HTTP export is unavailable")
                            })?;
                        let sensitive = *sensitive || inspector.is_sensitive(name, &v);
                        let value = FlowValue::from_json(v);
                        let value = if sensitive { value.sensitive() } else { value };
                        Ok((name.clone(), value))
                    })
                    .collect::<Result<FlowOutputs, StepError>>();
                (inspection, outputs)
            };
            session
                .emit(FlowEvent::ResponseReceived {
                    step_id: self.id.clone(),
                    status: response.status,
                    elapsed_ms: response.elapsed_ms,
                    inspection,
                })
                .await?;
            let failed = self.checks(&mut session, Ok(&response), &mut cx).await?;
            if !failed.is_empty() {
                // Preserve response-check error precedence, but independent export
                // errors make this an operational failure that cannot become XFAIL.
                if outputs.is_err() {
                    return Err(StepError::new("HttpCheck", "HTTP response check failed"));
                }
                return Err(StepError::assertion(
                    "HttpCheck",
                    failed,
                    "HTTP response check failed",
                ));
            }
            outputs
        })
    }
}
