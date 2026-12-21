//! In-memory checks shared by the standalone targets and their regression tests.
#![forbid(unsafe_code)]

mod calc_differential;
mod document;
mod includes;
mod json_path_differential;
mod sensitive;
mod sql;
pub use calc_differential::calc_differential;
pub use document::versioned_document;
pub use includes::file_includes;
pub use json_path_differential::json_path_differential;
pub use sensitive::sensitive_values;
pub use sql::sql_policy;

use common_flow::{
    calc::{identifier_spans, DecimalContext, Expression},
    FlowValue, TemplatePart, TextTemplate, ValueReference,
};
use http_flow::{
    parse_body_expression, parse_condition_expression, parse_text_expression, protocol::JsonPath,
    write_body_expression, write_condition_expression, write_text_expression,
};
use serde_json::{json, Value};
use std::sync::LazyLock;

// Keep the original input intact. In particular, don't cut a UTF-8 character or
// turn a malformed expression into a valid prefix when a replay exceeds the cap.
fn text(data: &[u8], limit: usize) -> Option<&str> {
    if data.len() > limit {
        return None;
    }
    std::str::from_utf8(data).ok()
}

fn binding(name: &str) -> Result<i32, String> {
    match name {
        "missing" => Err("unbound variable".into()),
        "zero" => Ok(0),
        "price" => Ok(7),
        _ => Ok(-2),
    }
}

pub fn calc(data: &[u8]) {
    // Include the first byte over the parser's 64 KiB limit.
    let Some(source) = text(data, 64 * 1024 + 1) else {
        return;
    };
    let legacy = Expression::parse(source);
    let context = DecimalContext::default();
    let decimal = Expression::parse_decimal(source, context);

    // Identifier ranges are byte offsets used by expression editors. Check
    // them once per source, including decimal-only syntax such as round(x, 2).
    if let Ok(expr) = legacy.as_ref().or(decimal.as_ref()) {
        let mut end = 0;
        for (range, name) in identifier_spans(source, expr.mode()).expect("parsed expression") {
            assert!(end <= range.start && range.start < range.end);
            end = range.end;
            let token = &source[range];
            if !token.starts_with('`') {
                assert_eq!(token, name);
            }
        }
    }

    if let Ok(expr) = legacy {
        if let Ok(value) = expr.evaluate(|name| binding(name).map(f64::from)) {
            assert!(value.is_finite());
        }
    }
    if let Ok(expr) = decimal {
        if let Ok(value) = expr.evaluate_decimal(|name| binding(name).map(Into::into)) {
            assert!(value.normalized().digits() <= context.precision);
            if expr.variables().next().is_none() {
                assert_eq!(
                    ValueReference::Calc(expr).constant_value(),
                    Some(value.into())
                );
            }
        }
    }
}

// The first line optionally supplies a formula. Map a typed text template
// over the remaining lines, sharing the evaluator's operation budget.
fn render_rows(source: &str) -> Option<FlowValue> {
    const ROWS: usize = 32;
    // Normalize line separators only. A standalone CR is part of the literal row.
    let normalized = source.contains('\r').then(|| source.replace("\r\n", "\n"));
    let source = normalized.as_deref().unwrap_or(source);
    let (formula, rows) = source.split_once('\n').unwrap_or(("index", source));
    let calc = Expression::parse(formula).ok()?;
    let parts = TextTemplate::parts([
        TemplatePart::Calc(calc),
        TemplatePart::Literal(":".into()),
        TemplatePart::input("item"),
    ]);
    ValueReference::map(
        ValueReference::array(rows.splitn(ROWS, '\n').map(ValueReference::literal)),
        "item",
        Some("index".into()),
        ROWS,
        ValueReference::String(parts),
    )
    .constant_value()
}

pub fn typed_expression(data: &[u8]) {
    let Some(source) = text(data, 8192) else {
        return;
    };
    if let Some(value) = render_rows(source) {
        assert_eq!(FlowValue::from_typed_json(value.to_typed_json()), Ok(value));
    }
}

// Cap the editor input well below 2 MiB so indentation added by the pretty
// writers stays within the field parsers' size limit, even for nested JSON.
const FIELD_BYTES: usize = 4096;

pub fn http_condition(data: &[u8]) {
    let Some(source) = text(data, FIELD_BYTES) else {
        return;
    };
    if let Ok(condition) = parse_condition_expression(source) {
        let encoded = match &condition {
            Some(value) => write_condition_expression(value).expect("encode condition"),
            None => String::new(),
        };
        assert_eq!(
            parse_condition_expression(&encoded).expect("reparse condition"),
            condition
        );
    }
}

pub fn http_body(data: &[u8]) {
    let Some(source) = text(data, FIELD_BYTES) else {
        return;
    };
    if let Ok(body) = parse_body_expression(source) {
        let encoded = write_body_expression(&body).expect("encode body");
        assert_eq!(parse_body_expression(&encoded).expect("reparse body"), body);
    }
}

pub fn http_text(data: &[u8]) {
    let Some(source) = text(data, FIELD_BYTES) else {
        return;
    };
    if let Ok(template) = parse_text_expression(source) {
        let encoded = write_text_expression(&template).expect("encode text");
        assert_eq!(
            parse_text_expression(&encoded).expect("reparse text"),
            template
        );
    }
}

static ROOTS: LazyLock<[Value; 2]> = LazyLock::new(|| {
    [
        json!({"items":[{"id":7},null],"茶":{"🍵":[true,false]}}),
        json!([{"name":"first"},[1,2]]),
    ]
});

pub fn json_path(data: &[u8]) {
    let Some(source) = text(data, FIELD_BYTES) else {
        return;
    };
    if let Ok(path) = JsonPath::compile(source) {
        assert_eq!(path.source(), source);
        for root in ROOTS.iter() {
            let result = path.resolve(root);
            if source == "$" {
                assert_eq!(result, Ok(root));
            }
        }
    }
}

#[cfg(test)]
mod tests;
