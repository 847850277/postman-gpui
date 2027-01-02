use std::collections::BTreeMap;

use postman_http::request::{HttpMethod, RedirectPolicy};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct HttpStepDefinition {
    pub id: String,
    pub name: String,
    pub when: Option<ConditionExpr>,
    pub request: HttpRequestTemplate,
    pub checks: Vec<ResponseCheck>,
    pub exports: Vec<ResponseExport>,
}

impl HttpStepDefinition {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        request: HttpRequestTemplate,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            when: None,
            request,
            checks: Vec::new(),
            exports: Vec::new(),
        }
    }

    pub fn when(mut self, condition: ConditionExpr) -> Self {
        self.when = Some(condition);
        self
    }

    pub fn check(mut self, check: ResponseCheck) -> Self {
        self.checks.push(check);
        self
    }

    pub fn export(mut self, export: ResponseExport) -> Self {
        self.exports.push(export);
        self
    }

    pub fn options(mut self, options: RequestOptionOverrides) -> Self {
        self.request.options = options;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RequestOptionOverrides {
    pub timeout_ms: Option<u64>,
    pub redirect_policy: Option<RedirectPolicy>,
    pub max_redirect_hops: Option<u32>,
}

impl RequestOptionOverrides {
    pub fn is_empty(&self) -> bool {
        self.timeout_ms.is_none()
            && self.redirect_policy.is_none()
            && self.max_redirect_hops.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExpectedError {
    Timeout,
    RedirectLimit,
    Network,
    InvalidRequest,
    InvalidResponse,
    ResponseTooLarge,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthTemplate {
    HmacSha256 { secret: TextTemplate, param: String },
}

pub fn validate_signature_param(param: &str) -> Result<(), String> {
    if param.is_empty()
        || !param
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    {
        Err("signature parameter must be a nonempty URL-unreserved name".into())
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpRequestTemplate {
    pub method: HttpMethod,
    pub url: TextTemplate,
    pub headers: Vec<(TextTemplate, TextTemplate)>,
    pub body: BodyTemplate,
    pub options: RequestOptionOverrides,
    pub auth: Option<AuthTemplate>,
}

impl HttpRequestTemplate {
    pub fn new(method: HttpMethod, url: TextTemplate) -> Self {
        Self {
            method,
            url,
            headers: Vec::new(),
            body: BodyTemplate::None,
            options: RequestOptionOverrides::default(),
            auth: None,
        }
    }

    pub fn options(mut self, options: RequestOptionOverrides) -> Self {
        self.options = options;
        self
    }

    pub fn header(mut self, name: TextTemplate, value: TextTemplate) -> Self {
        self.headers.push((name, value));
        self
    }

    pub fn json_body(mut self, body: TextTemplate) -> Self {
        self.body = BodyTemplate::Json(body);
        self
    }

    /// Resolve a structured JSON value before serialization, preserving types and escaping strings.
    pub fn json_value_body(mut self, body: JsonTemplate) -> Self {
        self.body = BodyTemplate::JsonValue(body);
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BodyTemplate {
    None,
    /// Raw JSON text interpolation. Callers are responsible for quoting and escaping its values.
    Json(TextTemplate),
    /// Structured values are resolved first and serialized as JSON exactly once.
    JsonValue(JsonTemplate),
    Raw(TextTemplate),
    UrlEncoded(TextTemplate),
    File(TextTemplate),
}

/// A JSON value expression, independent of a text format or editor. References retain their
/// original JSON types. Object keys and literal values are never interpreted as templates.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonTemplate {
    Literal(Value),
    /// Render a text template, then encode it as a JSON string.
    String(TextTemplate),
    Input(String),
    StepOutput {
        step_id: String,
        name: String,
    },
    Coalesce(Vec<JsonTemplate>),
    Object(BTreeMap<String, JsonTemplate>),
    Array(Vec<JsonTemplate>),
    Calc(String),
}

impl JsonTemplate {
    pub fn literal(value: impl Into<Value>) -> Self {
        Self::Literal(value.into())
    }

    pub fn input(name: impl Into<String>) -> Self {
        Self::Input(name.into())
    }

    pub fn step_output(step_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::StepOutput {
            step_id: step_id.into(),
            name: name.into(),
        }
    }

    pub fn coalesce(candidates: impl IntoIterator<Item = Self>) -> Self {
        Self::Coalesce(candidates.into_iter().collect())
    }

    pub fn object<K: Into<String>>(fields: impl IntoIterator<Item = (K, Self)>) -> Self {
        Self::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        )
    }

    pub fn array(items: impl IntoIterator<Item = Self>) -> Self {
        Self::Array(items.into_iter().collect())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResponseCheck {
    StatusEquals(u16),
    JsonValueEquals {
        path: String,
        expected: JsonTemplate,
    },
    HeaderExists {
        name: String,
    },
    HeaderContains {
        name: String,
        expected: TextTemplate,
    },
    BodyContains {
        expected: TextTemplate,
    },
    RedirectsEquals(usize),
    ErrorEquals(ExpectedError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseExport {
    pub name: String,
    pub json_path: String,
    pub sensitive: bool,
}

impl ResponseExport {
    pub fn json(name: impl Into<String>, json_path: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            json_path: json_path.into(),
            sensitive: false,
        }
    }

    pub fn sensitive(mut self) -> Self {
        self.sensitive = true;
        self
    }
}

/// Text templates contain explicit references; literal text is never recursively interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextTemplate {
    pub parts: Vec<TemplatePart>,
}

impl TextTemplate {
    pub fn literal(value: impl Into<String>) -> Self {
        Self {
            parts: vec![TemplatePart::Literal(value.into())],
        }
    }

    pub fn parts(parts: impl IntoIterator<Item = TemplatePart>) -> Self {
        Self {
            parts: parts.into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePart {
    Literal(String),
    Input(String),
    StepOutput { step_id: String, name: String },
    Coalesce(Vec<TextTemplate>),
    Calc(String),
}

impl TemplatePart {
    pub fn literal(value: impl Into<String>) -> Self {
        Self::Literal(value.into())
    }

    pub fn input(name: impl Into<String>) -> Self {
        Self::Input(name.into())
    }

    pub fn step_output(step_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::StepOutput {
            step_id: step_id.into(),
            name: name.into(),
        }
    }

    pub fn coalesce(candidates: impl IntoIterator<Item = Self>) -> Self {
        Self::Coalesce(
            candidates
                .into_iter()
                .map(|part| TextTemplate::parts([part]))
                .collect(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpEvent {
    RequestPrepared {
        step_id: String,
        /// Bounded parameters before transport execution; not a wire capture.
        /// Accessors default to sanitized data; original_json is explicit local inspection only.
        inspection: crate::InspectionValue,
    },
    ResponseReceived {
        step_id: String,
        status: u16,
        elapsed_ms: u128,
        /// Bounded terminal response, available even when checks fail.
        /// Accessors default to sanitized data; original_json is explicit local inspection only.
        inspection: crate::InspectionValue,
    },
    CheckFinished {
        step_id: String,
        check: String,
        /// Safe categorical/numeric detail; never includes response or template text.
        inspection: String,
        success: bool,
        message: Option<String>,
    },
}
/// A boolean condition expression evaluated before executing a step.
#[derive(Debug, Clone, PartialEq)]
pub enum ConditionExpr {
    Eq(JsonTemplate, JsonTemplate),
    Ne(JsonTemplate, JsonTemplate),
    Gt(JsonTemplate, JsonTemplate),
    Gte(JsonTemplate, JsonTemplate),
    Lt(JsonTemplate, JsonTemplate),
    Lte(JsonTemplate, JsonTemplate),
    In(JsonTemplate, JsonTemplate),
    And(Vec<ConditionExpr>),
    Or(Vec<ConditionExpr>),
    Not(Box<ConditionExpr>),
}

impl ConditionExpr {
    pub fn eq(left: impl Into<JsonTemplate>, right: impl Into<JsonTemplate>) -> Self {
        Self::Eq(left.into(), right.into())
    }
    pub fn ne(left: impl Into<JsonTemplate>, right: impl Into<JsonTemplate>) -> Self {
        Self::Ne(left.into(), right.into())
    }
    pub fn gt(left: impl Into<JsonTemplate>, right: impl Into<JsonTemplate>) -> Self {
        Self::Gt(left.into(), right.into())
    }
    pub fn gte(left: impl Into<JsonTemplate>, right: impl Into<JsonTemplate>) -> Self {
        Self::Gte(left.into(), right.into())
    }
    pub fn lt(left: impl Into<JsonTemplate>, right: impl Into<JsonTemplate>) -> Self {
        Self::Lt(left.into(), right.into())
    }
    pub fn lte(left: impl Into<JsonTemplate>, right: impl Into<JsonTemplate>) -> Self {
        Self::Lte(left.into(), right.into())
    }
    pub fn is_in(item: impl Into<JsonTemplate>, collection: impl Into<JsonTemplate>) -> Self {
        Self::In(item.into(), collection.into())
    }
    pub fn and(conditions: impl IntoIterator<Item = ConditionExpr>) -> Self {
        Self::And(conditions.into_iter().collect())
    }
    pub fn or(conditions: impl IntoIterator<Item = ConditionExpr>) -> Self {
        Self::Or(conditions.into_iter().collect())
    }
    #[allow(clippy::should_implement_trait)]
    pub fn not(condition: ConditionExpr) -> Self {
        Self::Not(Box::new(condition))
    }
}

impl std::ops::Not for ConditionExpr {
    type Output = Self;
    fn not(self) -> Self::Output {
        Self::Not(Box::new(self))
    }
}
