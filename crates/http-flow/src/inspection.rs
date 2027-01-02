//! Bounded, redacted values for interactive inspection. Execution bindings remain unchanged.
use serde_json::Value;
use std::{collections::BTreeSet, sync::Arc};

mod http;

const MAX_BYTES: usize = 16 * 1024;
const MAX_NODES: usize = 2048;
const MAX_SECRET_BYTES: usize = 256 * 1024;

/// A bounded sanitized value. HTTP snapshots additionally retain an in-memory
/// original for explicit local inspection; ordinary accessors and Debug stay sanitized.
#[derive(Clone, PartialEq, Eq)]
pub struct InspectionValue {
    value: Option<Arc<Value>>,
    redacted_paths: Arc<Vec<String>>,
    json: Option<Arc<str>>,
    original_json: Option<Arc<str>>,
}
impl std::fmt::Debug for InspectionValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InspectionValue")
            .field("value", &self.value)
            .field("redacted_paths", &self.redacted_paths)
            .finish_non_exhaustive()
    }
}
impl InspectionValue {
    pub fn value(&self) -> Option<&Value> {
        self.value.as_deref()
    }
    /// JSON pointers; the empty pointer means the whole value was redacted.
    pub fn redacted_paths(&self) -> &[String] {
        &self.redacted_paths
    }
    pub fn is_truncated(&self) -> bool {
        self.value.is_none()
    }
    pub fn kind(&self) -> &'static str {
        if self.redacted_paths.iter().any(String::is_empty) {
            return "redacted";
        }
        match self.value() {
            None => "unavailable (size limit)",
            Some(Value::Null) => "null",
            Some(Value::Bool(_)) => "boolean",
            Some(Value::Number(_)) => "number",
            Some(Value::String(_)) => "string",
            Some(Value::Array(_)) => "array",
            Some(Value::Object(_)) => "object",
        }
    }
    pub fn byte_len(&self) -> usize {
        self.json.as_ref().map_or(0, |s| s.len())
    }
    pub fn json(&self) -> Option<String> {
        self.json.as_ref().map(|v| v.to_string())
    }
    /// Unredacted HTTP preview, for an explicit local reveal/copy action only.
    /// Never persist or include it in logs/reports. Size and content omissions
    /// still apply. Non-HTTP values and over-budget originals return None.
    pub fn original_json(&self) -> Option<&str> {
        self.original_json.as_deref()
    }
    /// Retention cost of both JSON representations, including the original.
    pub fn retained_byte_len(&self) -> usize {
        self.byte_len() + self.original_json.as_ref().map_or(0, |v| v.len())
    }
}

pub(crate) type HostSecret = dyn Fn(&common_flow::FlowValue) -> bool + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct Redactor {
    host_secret: Option<Arc<HostSecret>>,
    secrets: BTreeSet<String>,
    bytes: usize,
    exhausted: bool,
}
impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor")
            .field("exhausted", &self.exhausted)
            .finish_non_exhaustive()
    }
}
pub(crate) use common_flow::sensitive_name;
impl Redactor {
    pub(crate) fn with_host_secret(check: Arc<HostSecret>) -> Self {
        Self {
            host_secret: Some(check),
            ..Self::default()
        }
    }

    fn insert_secret_variants(&mut self, text: &str) {
        if text.is_empty() || self.exhausted {
            return;
        }
        if text.len() > MAX_SECRET_BYTES {
            self.exhausted = true;
            return;
        }
        let encoded = serde_json::to_string(text).expect("string serialization");
        let url = url::form_urlencoded::byte_serialize(text.as_bytes()).collect::<String>();
        let percent = url.replace('+', "%20");
        for pattern in [text, &encoded[1..encoded.len() - 1], &url, &percent] {
            if self.secrets.contains(pattern) {
                continue;
            }
            if self.bytes.saturating_add(pattern.len()) > MAX_SECRET_BYTES
                || self.secrets.len() >= 2048
            {
                self.exhausted = true;
                return;
            }
            self.bytes += pattern.len();
            self.secrets.insert(pattern.to_owned());
        }
    }
    fn remember_text(&mut self, text: &str) {
        self.remember_text_depth(text, 0, 0);
    }
    fn remember_text_depth(&mut self, text: &str, value_depth: usize, decode_depth: usize) {
        self.insert_secret_variants(text);
        if self.exhausted || decode_depth >= 4 {
            return;
        }
        if text.contains('%') {
            let decoded = percent_encoding::percent_decode_str(text).decode_utf8_lossy();
            if decoded.as_ref() != text {
                self.insert_secret_variants(decoded.as_ref());
            }
        }
        if !self.exhausted && text.contains('\\') {
            let quoted = format!("\"{text}\"");
            if let Ok(unescaped) = serde_json::from_str::<String>(&quoted) {
                if unescaped != text {
                    self.insert_secret_variants(&unescaped);
                }
            }
        }
        let trimmed = text.trim_start();
        if !self.exhausted
            && (trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"'))
        {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                self.remember_depth(&parsed, value_depth, decode_depth + 1);
            }
        }
    }
    fn remember_url_component(&mut self, raw: &str) {
        self.remember_text(raw);
    }
    pub(crate) fn body(&mut self, body: &postman_http::request::RequestBody) {
        use postman_http::request::{MultipartValue, RequestBody};
        match body {
            RequestBody::UrlEncoded(text) => {
                self.form_secrets(text);
            }
            RequestBody::Multipart(parts) => {
                for part in parts {
                    if sensitive_name(&part.name) {
                        if let MultipartValue::Text(text) = &part.value {
                            self.remember_text(text);
                        }
                    }
                }
            }
            RequestBody::Json(text) | RequestBody::Raw(text) => {
                if let Ok(value) = serde_json::from_str::<Value>(text) {
                    if self.secrets.contains(text) {
                        self.remember(&value);
                    }
                    self.discover(&value);
                } else if self.secrets.contains(text) && text.contains('=') {
                    self.form_secrets(text);
                }
            }
            _ => {}
        }
    }
    fn form_secrets(&mut self, text: &str) {
        self.parameter_secrets(text, self.secrets.contains(text), sensitive_name);
    }
    // A whole private source protects every pair. Mixed templates register
    // their private fragments independently, including encoded values.
    fn parameter_secrets(&mut self, text: &str, whole: bool, private_name: fn(&str) -> bool) {
        for pair in text.split('&') {
            let Some((name, value)) = url::form_urlencoded::parse(pair.as_bytes()).next() else {
                continue;
            };
            let (raw_name, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
            if whole || self.contains_secret(raw_name) {
                self.remember_text(&name);
            }
            if whole || private_name(&name) || self.contains_secret(raw_value) {
                self.remember_text(raw_value);
                self.remember_text(&value);
            }
        }
    }
    pub(crate) fn remember(&mut self, value: &Value) {
        self.remember_depth(value, 0, 0);
    }
    fn remember_depth(&mut self, value: &Value, value_depth: usize, decode_depth: usize) {
        if self.exhausted {
            return;
        }
        if value_depth > 32 {
            // Fail closed beyond the maximum preview traversal depth.
            self.exhausted = true;
            return;
        }
        match value {
            Value::Object(v) => {
                for (key, value) in v {
                    self.remember_text_depth(key, value_depth, decode_depth);
                    self.remember_depth(value, value_depth + 1, decode_depth);
                }
            }
            Value::Array(v) => {
                for value in v {
                    self.remember_depth(value, value_depth + 1, decode_depth);
                }
            }
            // Null stays masked at its private slot but is not a text alias.
            Value::Null => {}
            Value::String(v) => self.remember_text_depth(v, value_depth, decode_depth),
            v => self.insert_secret_variants(&v.to_string()),
        }
    }
    pub(crate) fn discover(&mut self, value: &Value) {
        match value {
            Value::Object(v) => {
                for (key, value) in v {
                    if sensitive_name(key) {
                        self.credential(key, value);
                    }
                    self.discover(value);
                }
            }
            Value::Array(v) => {
                for value in v {
                    self.discover(value);
                }
            }
            _ => {}
        }
    }
    // Repeated headers may be represented as nested arrays in JSON.
    fn credential(&mut self, name: &str, value: &Value) {
        match value {
            Value::Array(items) => {
                for item in items {
                    self.credential(name, item);
                }
            }
            Value::String(text) => self.credential_header(name, text),
            _ => self.remember(value),
        }
    }
    pub(crate) fn headers(&mut self, headers: &[(String, String)]) {
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("location") || name.eq_ignore_ascii_case("referer") {
                // Location may be relative. Register its credentials before
                // projecting headers or any echoed values from the same response.
                if let Ok(url) =
                    url::Url::parse("https://inspection.invalid/").and_then(|base| base.join(value))
                {
                    self.url(url.as_str());
                }
            }
            if sensitive_name(name) {
                self.credential_header(name, value);
            }
        }
    }
    fn credential_header(&mut self, name: &str, value: &str) {
        self.remember_text(value);
        if name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("proxy-authorization")
        {
            if let Some((_, token)) = value.split_once(char::is_whitespace) {
                self.remember_text(token.trim());
            }
        }
        // Only cookies contain name=value pairs. '=' in an opaque header
        // (notably Basic's Base64 padding) must not become its own secret.
        if !name.eq_ignore_ascii_case("cookie") && !name.eq_ignore_ascii_case("set-cookie") {
            return;
        }
        for part in value
            .split(';')
            .take(if name.eq_ignore_ascii_case("set-cookie") {
                1
            } else {
                usize::MAX
            })
        {
            if let Some((_, value)) = part.split_once('=') {
                self.remember_text(value.trim());
            }
        }
    }
    pub(crate) fn url(&mut self, source: &str) {
        let private = self.secrets.contains(source);
        let query_credentials = |name: &str| {
            sensitive_name(name)
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    "key"
                        | "auth"
                        | "passwd"
                        | "sig"
                        | "signature"
                        | "x-amz-signature"
                        | "x-goog-signature"
                )
        };
        if let Ok(url) = url::Url::parse(source) {
            // Decomposition changes both spelling and scope. A private URL
            // also protects the base, path segments and decoded query pairs.
            if private {
                if let Some(host) = url.host_str() {
                    self.remember_text(host);
                }
                for part in url.path().split('/') {
                    self.remember_url_component(part);
                }
            }
            self.remember_url_component(url.username());
            if let Some(p) = url.password() {
                self.remember_url_component(p);
            }
            if let Some(query) = url.query() {
                self.parameter_secrets(query, private, query_credentials);
            }
            if let Some(f) = url.fragment() {
                self.remember_url_component(f);
            }
        } else if let Some((_, query)) =
            source.split('#').next().unwrap_or_default().split_once('?')
        {
            // Invalid and relative URLs can fail before signing or transport.
            // Discover raw and decoded credentials without accepting the URL.
            self.parameter_secrets(query, private, query_credentials);
        }
    }
    pub(crate) fn inspect(&self, name: &str, value: &Value, sensitive: bool) -> InspectionValue {
        let mut paths = Vec::new();
        let mut budget = Budget {
            bytes: MAX_BYTES,
            nodes: MAX_NODES,
        };
        let mut value = if sensitive || sensitive_name(name) || self.exhausted {
            paths.push(String::new());
            Some(Value::String("[REDACTED]".into()))
        } else {
            self.visit(value, "", 0, &mut budget, &mut paths)
        };
        if value
            .as_ref()
            .is_some_and(|v| serde_json::to_vec_pretty(v).map_or(true, |v| v.len() > MAX_BYTES))
        {
            value = None;
            paths.clear();
        }
        InspectionValue {
            original_json: None,
            json: value
                .as_ref()
                .and_then(|v| serde_json::to_string_pretty(v).ok())
                .map(Arc::from),
            value: value.map(Arc::new),
            redacted_paths: Arc::new(paths),
        }
    }
    fn visit(
        &self,
        value: &Value,
        path: &str,
        depth: usize,
        budget: &mut Budget,
        paths: &mut Vec<String>,
    ) -> Option<Value> {
        if depth > 32 || budget.nodes == 0 {
            return None;
        }
        budget.nodes -= 1;
        let redact = |paths: &mut Vec<String>| {
            paths.push(path.to_owned());
            Value::String("[REDACTED]".into())
        };
        match value {
            Value::Object(fields) => {
                let mut result = serde_json::Map::new();
                let previous_paths = paths.len();
                for (key, value) in fields {
                    budget.consume(key.len())?;
                    // Discard child pointers when replacing the entire subtree.
                    if self.contains_secret(key) {
                        paths.truncate(previous_paths);
                        return Some(redact(paths));
                    }
                    let child = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                    let value = if sensitive_name(key) {
                        paths.push(child);
                        Value::String("[REDACTED]".into())
                    } else {
                        self.visit(value, &child, depth + 1, budget, paths)?
                    };
                    result.insert(key.clone(), value);
                }
                Some(Value::Object(result))
            }
            Value::Array(values) => values
                .iter()
                .enumerate()
                .map(|(i, v)| self.visit(v, &format!("{path}/{i}"), depth + 1, budget, paths))
                .collect::<Option<Vec<_>>>()
                .map(Value::Array),
            Value::String(text) => {
                budget.consume(text.len())?;
                if self.sensitive_text(text) {
                    return Some(redact(paths));
                }
                Some(value.clone())
            }
            value => {
                let text = value.to_string();
                if self.secrets.contains(&text) || self.host_sensitive(value) {
                    return Some(redact(paths));
                }
                budget.consume(text.len())?;
                Some(value.clone())
            }
        }
    }
    fn sensitive_text(&self, text: &str) -> bool {
        self.contains_secret(text)
            || self.encoded_sensitive(text, 0)
            || url::Url::parse(text).is_ok_and(|url| {
                !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
            })
    }
    fn encoded_sensitive(&self, text: &str, depth: usize) -> bool {
        if depth >= 8 {
            return true;
        }
        fn protected(value: &Value) -> bool {
            match value {
                Value::Object(fields) => fields
                    .iter()
                    .any(|(k, v)| sensitive_name(k) || protected(v)),
                Value::Array(values) => values.iter().any(protected),
                _ => false,
            }
        }
        match serde_json::from_str::<Value>(text) {
            Ok(Value::String(decoded)) => {
                self.contains_secret(&decoded) || self.encoded_sensitive(&decoded, depth + 1)
            }
            Ok(value) => protected(&value) || (text.contains('\\') && self.host_sensitive(&value)),
            _ => false,
        }
    }
    fn contains_secret(&self, text: &str) -> bool {
        self.secrets.iter().any(|s| text.contains(s))
            || self
                .host_secret
                .as_ref()
                .is_some_and(|check| check(&text.into()))
    }
    fn host_sensitive(&self, value: &Value) -> bool {
        self.host_secret
            .as_ref()
            .is_some_and(|check| check(&common_flow::FlowValue::from_json(value.clone())))
    }
}
struct Budget {
    bytes: usize,
    nodes: usize,
}
impl Budget {
    fn consume(&mut self, amount: usize) -> Option<()> {
        self.bytes = self.bytes.checked_sub(amount)?;
        Some(())
    }
}
#[cfg(test)]
mod tests;

/// Run-local inspection with sanitized defaults and explicit local-only originals.
#[derive(Default, Debug, Clone)]
pub struct HttpInspector(Redactor);
impl HttpInspector {
    /// Check host credentials while building sanitized previews, before keys
    /// become JSON pointers. Explicit local originals keep their own policy.
    pub fn with_host_secrets(
        check: impl Fn(&common_flow::FlowValue) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self(Redactor::with_host_secret(Arc::new(check)))
    }

    /// Apply host-known secrets to event inspections without changing execution
    /// values, restoring omitted data, or enabling original-value retention.
    pub fn redact_event(&self, mut event: crate::HttpEvent) -> crate::HttpEvent {
        use crate::HttpEvent;
        match &mut event {
            HttpEvent::RequestPrepared { inspection, .. }
            | HttpEvent::ResponseReceived { inspection, .. } => {
                *inspection = self.redact_inspection(inspection);
            }
            _ => {}
        }
        event
    }

    fn redact_inspection(&self, inspection: &InspectionValue) -> InspectionValue {
        let Some(value) = inspection.value() else {
            return inspection.clone();
        };
        let mut redacted = self.0.inspect("", value, false);
        if let Some(value) = redacted.value() {
            // Preserve previous redaction markers only while their paths still
            // exist. Newly protected object keys can redact an entire ancestor;
            // retaining its old descendant pointers would expose those keys.
            let paths = inspection
                .redacted_paths()
                .iter()
                .filter(|path| value.pointer(path).is_some())
                .chain(redacted.redacted_paths().iter())
                .cloned()
                .collect::<BTreeSet<_>>();
            redacted.redacted_paths = Arc::new(paths.into_iter().collect());
        }
        redacted.original_json = inspection.original_json.clone();
        redacted
    }

    /// Bounded local inspection with sanitized defaults and an explicit original.
    /// Original data is for desktop reveal only, never logs or remote reports.
    pub fn inspect_value(&mut self, name: &str, value: &Value, sensitive: bool) -> InspectionValue {
        self.observe_named(name, value, sensitive);
        let mut preview = self.0.inspect(name, value, sensitive);
        preview.original_json = self.0.inspect_http(name, value).original_json;
        preview
    }
    pub fn observe(&mut self, value: &Value, sensitive: bool) {
        self.observe_named("", value, sensitive);
    }
    /// A binding can itself be a credential header, just like a nested field.
    pub fn observe_named(&mut self, name: &str, value: &Value, sensitive: bool) {
        if !name.is_empty() && sensitive_name(name) {
            self.0.credential(name, value);
        } else if sensitive {
            self.0.remember(value);
        }
        self.0.discover(value);
    }
    /// Protect an entire host-supplied string, including encoded credentials if it is a URL.
    pub fn protect(&mut self, private: &str) {
        self.0.remember_text(private);
        self.0.url(private);
    }
    /// Classify a full export independently of the bounded visual preview.
    pub fn is_sensitive(&self, name: &str, value: &Value) -> bool {
        if self.0.exhausted || sensitive_name(name) {
            return true;
        }
        match value {
            Value::Object(fields) => fields
                .iter()
                .any(|(key, v)| self.0.contains_secret(key) || self.is_sensitive(key, v)),
            Value::Array(items) => items.iter().any(|v| self.is_sensitive("", v)),
            Value::String(text) => self.0.sensitive_text(text),
            scalar => self.0.secrets.contains(&scalar.to_string()) || self.0.host_sensitive(scalar),
        }
    }
    pub fn request(&mut self, request: &postman_http::request::Request) -> InspectionValue {
        let mut preview = self.request_for_local_inspection(request);
        preview.original_json = None;
        preview
    }
    /// Desktop-only bounded snapshot. Never forward originals to logs or remote hosts.
    pub fn request_for_local_inspection(
        &mut self,
        request: &postman_http::request::Request,
    ) -> InspectionValue {
        self.observe_request(request);
        self.0.request(request)
    }
    /// Register credentials without constructing or retaining a preview.
    pub fn observe_request(&mut self, request: &postman_http::request::Request) {
        self.0.url(&request.url);
        self.0.headers(&request.headers);
        self.0.body(&request.body);
    }
    pub fn response(&mut self, response: &postman_http::HttpResponse) -> InspectionValue {
        let mut preview = self.response_for_local_inspection(response);
        preview.original_json = None;
        preview
    }
    /// Desktop-only bounded snapshot. Default copy and Debug remain sanitized.
    pub fn response_for_local_inspection(
        &mut self,
        response: &postman_http::HttpResponse,
    ) -> InspectionValue {
        self.0.headers(&response.headers);
        self.0.response(response)
    }
}
