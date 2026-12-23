//! Diagnostics are part of the authoring protocol. Serde, SQL parsers and HTTP
//! transports may quote source values in errors; never forward those strings.
use common_flow as core;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FlowDiagnosticLocation {
    pub field: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub step_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub api_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub column: Option<usize>,
}

impl FlowDiagnosticLocation {
    pub(super) fn at(field: &str) -> Self {
        Self {
            field: field.into(),
            ..Self::default()
        }
    }
    pub(super) fn child(&self, key: &str) -> Self {
        let field = match (self.field.as_str(), key) {
            (_, "" | ".") => self.field.clone(),
            ("$", _) => key.into(),
            (_, key) if key.starts_with('[') => format!("{}{key}", self.field),
            _ => format!("{}.{key}", self.field),
        };
        Self {
            field,
            ..self.clone()
        }
    }
    pub(super) fn error(&self, code: &str, message: &str, hint: &str) -> FlowDiagnostic {
        FlowDiagnostic {
            code: code.into(),
            location: self.clone(),
            message: message.into(),
            hint: hint.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct FlowDiagnostic {
    pub code: String,
    pub location: FlowDiagnosticLocation,
    pub message: String,
    pub hint: String,
}

impl fmt::Display for FlowDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.location.file {
            write!(f, "{file}: ")?;
        }
        write!(f, "{} at {}", self.code, self.location.field)?;
        if let Some(line) = self.location.line {
            write!(f, " ({line}:{})", self.location.column.unwrap_or(1))?;
        }
        write!(f, ": {}. {}", self.message, self.hint)
    }
}

pub enum FlowProblem {
    Document(Box<FlowDiagnostic>),
    Compile(Vec<core::Diagnostic>),
    #[cfg(feature = "http")]
    LegacyDocument(http_flow::DocumentError),
    #[cfg(feature = "http")]
    LegacyCompile(Vec<http_flow::Diagnostic>),
}

impl From<FlowDiagnostic> for FlowProblem {
    fn from(d: FlowDiagnostic) -> Self {
        Self::Document(Box::new(d))
    }
}

impl FlowProblem {
    pub fn diagnostics(&self) -> Vec<FlowDiagnostic> {
        match self {
            Self::Document(d) => vec![(**d).clone()],
            Self::Compile(ds) => ds.iter().map(from_core).collect(),
            #[cfg(feature = "http")]
            Self::LegacyCompile(ds) => ds
                .iter()
                .map(|d| {
                    let mut at = FlowDiagnosticLocation::at(&compiler_field(&d.location.field));
                    at.step_id = d.location.step_id.as_deref().and_then(safe_id);
                    at.api_id = d.location.api_id.as_deref().and_then(safe_api_id);
                    let code=format!("{:?}", d.code);
                    // Legacy InvalidRequest covers several field-specific repairs.
                    let hint=match d.message.as_str() {
                        "HTTP status must be between 100 and 599"=>Some("Use a status from 100 through 599."),
                        "header name cannot be empty"=>Some("Supply an HTTP header name."),
                        "request URL is empty"=>Some("Supply a nonempty URL or URL expression."),
                        "signature parameter must be a nonempty URL-unreserved name"=>Some("Use only URL-unreserved characters in the HMAC parameter name."),
                        "hmac_sha256 signs URL query parameters and an optional url_encoded body"=>Some("Use an empty or url_encoded body with HMAC signing."),
                        "literal JSON template is not valid JSON"=>Some("Supply a valid JSON value or correct the template."),
                        _=>None,
                    };
                    match hint {Some(hint)=>at.error(&code,&d.message,hint),None=>diagnostic(&code,&at)}
                })
                .collect(),
            #[cfg(feature = "http")]
            Self::LegacyDocument(d) => {
                let mut at = FlowDiagnosticLocation::at(&safe_path(&d.field));
                at.line = d.line;
                at.column = d.column;
                vec![schema_error(&at, &d.message, &format!("{:?}", d.code))]
            }
        }
    }
}
impl fmt::Debug for FlowProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.diagnostics()).finish()
    }
}
impl fmt::Display for FlowProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, diagnostic) in self.diagnostics().iter().enumerate() {
            if i != 0 {
                writeln!(f)?;
            }
            diagnostic.fmt(f)?;
        }
        Ok(())
    }
}
impl std::error::Error for FlowProblem {}

// Report identifiers and field paths, never an arbitrary quoted key, URL or SQL fragment.
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

pub(crate) fn safe_id(s: &str) -> Option<String> {
    identifier(s).then(|| s.into())
}

pub(super) fn safe_api_id(s: &str) -> Option<String> {
    (s.len() <= 128 && s.split('.').all(identifier)).then(|| s.into())
}

// Legacy compiler paths quote map keys. Convert only safe identifiers into
// escaped source fields, before attributing them to included files.
#[cfg(feature = "http")]
fn compiler_field(field: &str) -> String {
    let mut rest = field;
    let mut path = String::new();
    while let Some((before, after)) = rest.split_once("[\"") {
        let Some((key, after)) = after.split_once("\"]") else {
            return "$".into();
        };
        if !(identifier(key) || before == "apis" && safe_api_id(key).is_some()) {
            return "$".into();
        }
        path.push_str(before);
        path.push('.');
        path.push_str(&core::field_path::key(key));
        rest = after;
    }
    path.push_str(rest);
    safe_path(&path)
}

/// Bound a source field and omit unsafe key text from authoring responses.
pub fn safe_path(s: &str) -> String {
    if s.len() > 512 {
        return "$".into();
    }
    let mut bytes = s.bytes();
    while let Some(c) = bytes.next() {
        if c == b'\\' && matches!(bytes.next(), Some(b'.' | b'[' | b']' | b'$')) {
            continue;
        }
        if !c.is_ascii_alphanumeric() && !b"._-[]$".contains(&c) {
            return "$".into();
        }
    }
    s.to_owned()
}

pub(super) fn from_core(d: &core::Diagnostic) -> FlowDiagnostic {
    let mut at = FlowDiagnosticLocation::at(&safe_path(&d.location.field));
    at.step_id = d.location.step_id.as_deref().and_then(safe_id);
    if let core::DiagnosticCode::Domain(code) = &d.code {
        // sql-flow supplies categorical, source-free messages and remediation.
        return at.error(
            code,
            &d.message,
            d.hint.as_deref().unwrap_or("Check the domain step fields."),
        );
    }
    let mut out = diagnostic(&format!("{:?}", d.code), &at);
    if let Some(hint) = &d.hint {
        out.hint.clone_from(hint);
    }
    out
}

pub(super) fn diagnostic(code: &str, at: &FlowDiagnosticLocation) -> FlowDiagnostic {
    let (message, hint) = match code {
        "InvalidName" => (
            "Invalid or reserved name",
            "Use a nonblank name and avoid reserved bindings.",
        ),
        "DuplicateName" => (
            "Name already declared",
            "Use distinct names within this scope.",
        ),
        "EmptyFlow" => ("Step group is empty", "Add at least one step."),
        "StepLimitExceeded" => (
            "Flow exceeds the configured step limit",
            "Reduce the total number of steps, including nested steps.",
        ),
        "UnknownInput" => (
            "Input is unavailable in this scope",
            "Declare the input or use a visible loop binding.",
        ),
        "UnavailableOutput" => (
            "Referenced output is unavailable",
            "Reference a declared export of an earlier step in this scope.",
        ),
        "SqlExpression" => (
            "invalid SQL value expression",
            "use a valid common-flow reference, typed literal, or decimal calc expression",
        ),
        "InvalidExpression" => (
            "Invalid value expression",
            "Use a literal, a valid typed value, an in-scope reference or a supported expression.",
        ),
        "InvalidGetPath" => (
            "Invalid get path",
            "Use a static array of string object keys or nonnegative integer array indices.",
        ),
        "InvalidCondition" => (
            "Invalid condition",
            "Use a comparison with two expressions or combine conditions with and, or or not.",
        ),
        "ExpressionTooDeep" => (
            "Expression exceeds the nesting limit",
            "Simplify the expression or split it across steps.",
        ),
        "InvalidLoop" => (
            "Invalid loop configuration",
            "Check loop bounds, nesting, local bindings and child exports.",
        ),
        "UnknownApi" => (
            "Unknown API",
            "Declare the API under apis or use an inline request.",
        ),
        "UnknownArgument" | "MissingArgument" | "HttpBindings" => (
            "API bindings do not match its parameters",
            "Supply exactly the parameters declared by this API.",
        ),
        "InvalidJsonPath" => ("Invalid JSONPath", "Use a supported path starting at $."),
        "InvalidHeader" => (
            "Invalid HTTP header name",
            "Use a nonempty HTTP field name containing only token characters.",
        ),
        "InvalidRequest" => (
            "Invalid HTTP request",
            "Check the method, URL, signing options and response checks.",
        ),
        "UnknownField" => (
            "Unknown field",
            "Remove this field or use a property listed in the selected schema.",
        ),
        "MissingField" => (
            "Required field is missing",
            "Supply this field using the selected schema.",
        ),
        "UnknownStepKind" => (
            "Unregistered step kind",
            "Choose a kind from the server's enabled schema.",
        ),
        "InvalidDatasource" => (
            "Invalid datasource metadata",
            "Declare only dialect, write_policy and sensitive. Configure connections on the host.",
        ),
        "InvalidProjection" => (
            "Invalid SQL projection",
            "Use the fields required by the selected projection kind.",
        ),
        "InvalidInputValue" => (
            "Invalid typed input value",
            "Supply ordinary JSON or a valid typed value.",
        ),
        "UnsupportedVersion" => (
            "Unsupported schema_version",
            "Use schema_version 2 or enable HTTP for version 1.",
        ),
        "Syntax" => (
            "Invalid YAML syntax",
            "Check indentation, quoting and collection delimiters at the reported position.",
        ),
        "Serialization" => (
            "Cannot serialize the flow document",
            "Check that values and layout coordinates are representable in YAML.",
        ),
        _ => (
            "Invalid document structure",
            "Check field types and required properties against the selected schema.",
        ),
    };
    at.error(code, message, hint)
}

pub(super) fn schema_error(
    at: &FlowDiagnosticLocation,
    error: &str,
    default: &str,
) -> FlowDiagnostic {
    // Only extract identifier-shaped field names from serde's known diagnostics.
    let mut at = at.clone();
    let mut code = default;
    if let Some(path) = error.strip_prefix("invalid get path at ") {
        return diagnostic("InvalidGetPath", &at.child(&safe_path(path)));
    }
    for (prefix, category) in [
        ("unknown field `", "UnknownField"),
        ("missing field `", "MissingField"),
    ] {
        if let Some((key, _)) = error.strip_prefix(prefix).and_then(|s| s.split_once('`')) {
            if let Some(key) = safe_id(key) {
                if category != "UnknownField" || at.field.rsplit('.').next() != Some(key.as_str()) {
                    at = at.child(&key);
                }
            }
            code = category;
            break;
        }
    }
    if at.field == "datasources" || at.field.starts_with("datasources.") {
        code = "InvalidDatasource";
    } else if error == "invalid flow expression" {
        code = if at.step_id.is_some()
            && (at.field.contains(".params") || at.field.contains(".assertions["))
        {
            "SqlExpression"
        } else {
            "InvalidExpression"
        };
    } else if at.field.ends_with(".default") {
        code = "InvalidInputValue";
    } else if at.field.contains(".projection") || at.field.contains(".actual") {
        code = "InvalidProjection";
    } else if at.field.contains(".when")
        || at.field.contains(".until")
        || at.field.contains(".fail_when")
    {
        code = "InvalidCondition";
    }
    diagnostic(code, &at)
}

pub(super) fn serde_field(path: &serde_path_to_error::Path) -> String {
    let field = core::field_path::from_segments(path.iter().map(|segment| match segment {
        serde_path_to_error::Segment::Seq { index } => core::ValuePathSegment::Index(*index as u64),
        _ => core::ValuePathSegment::Key(segment.to_string()),
    }));
    safe_path(&field)
}

pub(super) fn decode<T: serde::de::DeserializeOwned>(
    value: serde_json::Value,
    at: &FlowDiagnosticLocation,
) -> Result<T, FlowProblem> {
    serde_path_to_error::deserialize(value).map_err(|e| {
        let field = serde_field(e.path());
        let mut location = at.child(&field);
        if location.field.starts_with("apis.") {
            location.api_id = e
                .path()
                .iter()
                .nth(1)
                .and_then(|key| safe_api_id(&key.to_string()));
        }
        schema_error(&location, &e.inner().to_string(), "Schema").into()
    })
}

#[cfg(test)]
mod tests {
    use super::safe_path;

    #[test]
    fn only_path_delimiters_can_be_escaped_in_reported_fields() {
        let path = r"editor.nodes.a\.b\[0\].x";
        assert_eq!(safe_path(path), path);
        for invalid in [
            r"nodes.a\other",
            r"nodes.a\\b",
            "nodes.a\\",
            r"nodes.a\.b/secret",
        ] {
            assert_eq!(safe_path(invalid), "$");
        }
        assert_eq!(safe_path(&"a".repeat(513)), "$");
    }
}
