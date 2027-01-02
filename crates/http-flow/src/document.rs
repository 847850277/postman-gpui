//! Standalone codecs for the editable inline HTTP step and its fields.
use std::fmt;
mod fields;
mod wire;
pub use fields::{
    decode_http_step, encode_http_step, parse_body_expression, parse_condition_expression,
    parse_header_expressions, parse_input_value, parse_text_expression, write_body_expression,
    write_condition_expression, write_header_expressions, write_response_check,
    write_text_expression,
};

const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentErrorCode {
    Syntax,
    Schema,
    LimitExceeded,
    Serialization,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentError {
    pub code: DocumentErrorCode,
    pub field: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub message: String,
}

impl DocumentError {
    fn new(code: DocumentErrorCode, field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code,
            field: field.into(),
            line: None,
            column: None,
            message: message.into(),
        }
    }
}

impl fmt::Display for DocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.field)?;
        if let Some(line) = self.line {
            write!(f, " at {line}:{}", self.column.unwrap_or(1))?;
        }
        write!(f, ": {}", self.message)
    }
}

impl std::error::Error for DocumentError {}
