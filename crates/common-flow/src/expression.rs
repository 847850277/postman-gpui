use crate::{
    calc::{ArithmeticMode, Expression},
    FlowValue, FlowValueKind,
};
use bigdecimal::BigDecimal;
mod functions;
mod namespace;
pub use functions::{UrlEncoding, ValueConversion};
use std::collections::{BTreeMap, BTreeSet};

/// Shared typed expression AST. `JsonTemplate` is the migration-friendly alias.
/// Coalesce selects the first *available* value (including null), as in v1.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueReference {
    Input(String),
    StepOutput {
        step_id: String,
        name: String,
    },
    Literal(FlowValue),
    /// Unicode scalar count for strings; element/member count for arrays/objects.
    Len(Box<ValueReference>),
    Convert {
        value: Box<ValueReference>,
        kind: ValueConversion,
    },
    UrlEncode {
        value: Box<ValueReference>,
        mode: UrlEncoding,
    },
    /// Strict typed access. Missing fields/indices are unavailable, explicit null is a value.
    Get {
        value: Box<ValueReference>,
        path: Vec<AccessKey>,
    },
    Coalesce(Vec<ValueReference>),
    String(TextTemplate),
    Array(Vec<ValueReference>),
    Object(BTreeMap<String, ValueReference>),
    Calc(Expression),
    /// Sanitized failures so far in the current iteration, empty outside a loop.
    IterationFailures,
    /// Lazy lexical parameters, evaluated in the caller scope. Only declared
    /// parameters and built-ins are visible to the inner expression.
    Scope {
        bindings: BTreeMap<String, ValueReference>,
        value: Box<ValueReference>,
    },
}
pub type JsonTemplate = ValueReference;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessKey {
    Field(String),
    Index(usize),
}
impl ValueReference {
    pub fn input(name: impl Into<String>) -> Self {
        Self::Input(name.into())
    }
    pub fn step_output(step_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::StepOutput {
            step_id: step_id.into(),
            name: name.into(),
        }
    }
    pub fn literal(value: impl Into<FlowValue>) -> Self {
        Self::Literal(value.into())
    }
    pub fn coalesce(candidates: impl IntoIterator<Item = Self>) -> Self {
        Self::Coalesce(candidates.into_iter().collect())
    }
    pub fn array(items: impl IntoIterator<Item = Self>) -> Self {
        Self::Array(items.into_iter().collect())
    }
    pub fn object<K: Into<String>>(items: impl IntoIterator<Item = (K, Self)>) -> Self {
        Self::Object(items.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    /// Sensitive literal seeds for authorized inspection adapters. This traverses
    /// the bounded syntax only; it never evaluates inputs or performs I/O. Hosts
    /// must use these raw values solely to redact projections, never publish them.
    pub fn sensitive_literals(&self) -> Result<Vec<FlowValue>, String> {
        let mut analysis = Analysis::default();
        analysis.value(self, 0)?;
        Ok(analysis.sensitive_literals)
    }

    /// Resolve a valid expression only if it is independent of session inputs,
    /// outputs, built-ins and iteration failures. Defaults are never assumed.
    /// Dynamic or invalid expressions return `None` and retain runtime evaluation.
    pub fn constant_value(&self) -> Option<FlowValue> {
        let mut analysis = Analysis::default();
        analysis.value(self, 0).ok()?;
        if !analysis.references.is_empty() || analysis.iteration_failures {
            return None;
        }
        self.evaluate(&ConstantResolver).ok()
    }
}
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone, PartialEq)]
pub enum TemplatePart {
    Literal(String),
    Input(String),
    StepOutput { step_id: String, name: String },
    Coalesce(Vec<TextTemplate>),
    Calc(Expression),
}
impl TemplatePart {
    pub fn input(name: impl Into<String>) -> Self {
        Self::Input(name.into())
    }
    pub fn step_output(step_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::StepOutput {
            step_id: step_id.into(),
            name: name.into(),
        }
    }
}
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reference {
    Input(String),
    Output(String, String),
    Symbol(String),
}
#[derive(Default)]
pub(crate) struct Analysis {
    pub(crate) legacy: bool,
    pub(crate) scope_depth: usize,
    pub references: BTreeSet<Reference>,
    pub sensitive: bool,
    pub sensitive_literals: Vec<FlowValue>,
    pub(crate) iteration_failures: bool,
    pub(crate) nodes: usize,
}
impl Analysis {
    fn calc(&mut self, expr: &Expression) {
        self.references.extend(expr.variables().map(calc_reference));
    }
    fn depth(depth: usize) -> Result<(), String> {
        if depth > 64 {
            Err("expressions may nest at most 64 levels".into())
        } else {
            Ok(())
        }
    }
    fn text(&mut self, text: &TextTemplate, depth: usize) -> Result<(), String> {
        Self::depth(depth)?;
        for part in &text.parts {
            match part {
                TemplatePart::Literal(_) => {}
                TemplatePart::Input(name) => {
                    self.references.insert(Reference::Input(name.clone()));
                }
                TemplatePart::StepOutput { step_id, name } => {
                    self.references
                        .insert(Reference::Output(step_id.clone(), name.clone()));
                }
                TemplatePart::Calc(expr) => self.calc(expr),
                TemplatePart::Coalesce(items) => {
                    if items.is_empty() {
                        return Err("coalesce requires at least one candidate".into());
                    }
                    for item in items {
                        self.text(item, depth + 1)?;
                    }
                }
            }
        }
        Ok(())
    }
    pub(crate) fn value(&mut self, value: &ValueReference, depth: usize) -> Result<(), String> {
        Self::depth(depth)?;
        self.nodes += 1;
        if !self.legacy && self.nodes > 10_000 {
            return Err("expression exceeds 10000 nodes".into());
        }
        match value {
            ValueReference::Len(value)
            | ValueReference::Convert { value, .. }
            | ValueReference::UrlEncode { value, .. } => self.value(value, depth + 1)?,
            ValueReference::Get { value, path } => {
                if path.is_empty()
                    || path.len() > 64
                    || path
                        .iter()
                        .any(|p| matches!(p,AccessKey::Field(s) if s.len()>4096))
                {
                    return Err("access requires 1..=64 bounded path segments".into());
                }
                self.value(value, depth + 1)?;
            }
            ValueReference::Literal(value) => {
                self.sensitive |= value.is_sensitive();
                if value.is_sensitive() {
                    self.sensitive_literals.push(value.clone());
                }
            }
            ValueReference::Input(name) => {
                self.references.insert(Reference::Input(name.clone()));
            }
            ValueReference::StepOutput { step_id, name } => {
                self.references
                    .insert(Reference::Output(step_id.clone(), name.clone()));
            }
            ValueReference::Scope { bindings, value } => {
                Self::depth(self.scope_depth + 1)?;
                self.scope_depth += 1;
                for binding in bindings.values() {
                    self.value(binding, 0)?;
                }
                let mut inner = Analysis {
                    legacy: self.legacy,
                    scope_depth: self.scope_depth,
                    ..Default::default()
                };
                inner.value(value, depth)?;
                self.nodes += inner.nodes;
                if !self.legacy && self.nodes > 10_000 {
                    return Err("expression exceeds 10000 nodes".into());
                }
                self.scope_depth -= 1;
                self.sensitive |= inner.sensitive;
                self.sensitive_literals.extend(inner.sensitive_literals);
                self.iteration_failures |= inner.iteration_failures;
                for reference in inner.references {
                    match &reference {
                        Reference::Input(name) | Reference::Symbol(name)
                            if bindings.contains_key(name) => {}
                        Reference::Input(name) | Reference::Symbol(name)
                            if crate::is_builtin_variable(name) =>
                        {
                            self.references.insert(reference);
                        }
                        _ => {
                            return Err(
                                "scoped expression must use declared parameters or built-ins"
                                    .into(),
                            )
                        }
                    }
                }
            }
            ValueReference::IterationFailures => self.iteration_failures = true,
            ValueReference::Calc(expr) => self.calc(expr),
            ValueReference::String(text) => {
                self.text(text, if self.legacy { 0 } else { depth + 1 })?
            }
            ValueReference::Array(items) | ValueReference::Coalesce(items) => {
                if matches!(value, ValueReference::Coalesce(_)) && items.is_empty() {
                    return Err("coalesce requires at least one candidate".into());
                }
                for item in items {
                    self.value(item, depth + 1)?;
                }
            }
            ValueReference::Object(fields) => {
                for (key, value) in fields {
                    self.sensitive |= crate::inspection::sensitive_name(key);
                    self.value(value, depth + 1)?;
                }
            }
        }
        Ok(())
    }
    pub(crate) fn condition(&mut self, expr: &ConditionExpr, depth: usize) -> Result<(), String> {
        Self::depth(depth)?;
        self.nodes += 1;
        if !self.legacy && self.nodes > 10_000 {
            return Err("expression exceeds 10000 nodes".into());
        }
        match expr {
            ConditionExpr::Eq(a, b)
            | ConditionExpr::Ne(a, b)
            | ConditionExpr::Gt(a, b)
            | ConditionExpr::Gte(a, b)
            | ConditionExpr::Lt(a, b)
            | ConditionExpr::Lte(a, b)
            | ConditionExpr::In(a, b) => {
                self.value(a, depth + 1)?;
                self.value(b, depth + 1)?;
            }
            ConditionExpr::And(items) | ConditionExpr::Or(items) => {
                for item in items {
                    self.condition(item, depth + 1)?;
                }
            }
            ConditionExpr::Not(inner) => self.condition(inner, depth + 1)?,
        }
        Ok(())
    }
}
pub(crate) fn calc_reference(name: &str) -> Reference {
    Reference::Symbol(name.into())
}
pub(crate) trait Resolver {
    fn legacy(&self) -> bool {
        false
    }
    fn resolve(&self, reference: &Reference) -> Result<FlowValue, String>;
    fn sensitive(&self, reference: &Reference) -> bool;
    fn inspection_sensitive(&self, reference: &Reference) -> bool {
        self.sensitive(reference)
    }
    fn failures(&self) -> FlowValue;
}

struct ConstantResolver;
impl Resolver for ConstantResolver {
    fn resolve(&self, _: &Reference) -> Result<FlowValue, String> {
        Err("constant expression cannot reference runtime values".into())
    }
    fn sensitive(&self, _: &Reference) -> bool {
        false
    }
    fn failures(&self) -> FlowValue {
        unreachable!("constant analysis excludes iteration failures")
    }
}
impl ValueReference {
    pub(crate) fn evaluate(&self, context: &dyn Resolver) -> Result<FlowValue, String> {
        let taint = if context.legacy() {
            false
        } else {
            let mut analysis = Analysis::default();
            analysis.value(self, 0)?;
            analysis.sensitive || analysis.references.iter().any(|r| context.sensitive(r))
        };
        let value = match self {
            Self::Convert { value, kind } => functions::convert(value.evaluate(context)?, *kind)?,
            Self::UrlEncode { value, mode } => functions::encode(value.evaluate(context)?, *mode)?,
            Self::Len(value) => {
                let value = value.evaluate(context)?;
                let len = match value.value() {
                    FlowValueKind::String(s) if s.len() <= 1_048_576 => s.chars().count(),
                    FlowValueKind::Array(v) if v.len() <= 100_000 => v.len(),
                    FlowValueKind::Object(v) if v.len() <= 100_000 => v.len(),
                    FlowValueKind::String(_)
                    | FlowValueKind::Array(_)
                    | FlowValueKind::Object(_) => {
                        return Err("length operand exceeds collection budget".into())
                    }
                    _ => return Err("len requires a string, array, or object".into()),
                };
                FlowValue::from(len as i128).taint(value.is_sensitive())
            }
            Self::Get { value, path } => {
                let root = value.evaluate(context)?;
                let mut current = &root;
                for key in path {
                    current = match (key, current.value()) {
                        (AccessKey::Field(k), FlowValueKind::Object(v)) => {
                            v.get(k).ok_or("object field is unavailable")?
                        }
                        (AccessKey::Index(i), FlowValueKind::Array(v)) => {
                            v.get(*i).ok_or("array index is unavailable")?
                        }
                        _ => return Err("access path does not match the value type".into()),
                    };
                }
                current.clone().taint(root.is_sensitive())
            }
            Self::Literal(v) => v.clone(),
            Self::Input(name) => context.resolve(&Reference::Input(name.clone()))?,
            Self::StepOutput { step_id, name } => {
                context.resolve(&Reference::Output(step_id.clone(), name.clone()))?
            }
            Self::IterationFailures => context.failures(),
            Self::Scope { bindings, value } => value.evaluate(&ScopedResolver {
                bindings,
                parent: context,
            })?,
            Self::Coalesce(items) => items
                .iter()
                .find_map(|v| v.evaluate(context).ok())
                .ok_or("none of the coalesce candidates were available at runtime")?,
            Self::String(text) => text.evaluate(context)?,
            Self::Calc(expr) => evaluate_calc(expr, context)?,
            Self::Array(items) => make_value(
                context.legacy(),
                FlowValueKind::Array(
                    items
                        .iter()
                        .map(|v| v.evaluate(context))
                        .collect::<Result<_, _>>()?,
                ),
            ),
            Self::Object(fields) => make_value(
                context.legacy(),
                FlowValueKind::Object(
                    fields
                        .iter()
                        .map(|(k, v)| Ok((k.clone(), v.evaluate(context)?)))
                        .collect::<Result<_, String>>()?,
                ),
            ),
        };
        if context.legacy() {
            let mut analysis = Analysis {
                legacy: true,
                ..Default::default()
            };
            analysis.value(self, 0)?;
            Ok(value.taint_inspection(
                analysis.sensitive
                    || analysis
                        .references
                        .iter()
                        .any(|r| context.inspection_sensitive(r)),
            ))
        } else {
            Ok(value.taint(taint))
        }
    }
}
impl TextTemplate {
    fn evaluate(&self, context: &dyn Resolver) -> Result<FlowValue, String> {
        let mut result = String::new();
        let mut sensitive = false;
        for part in &self.parts {
            let value = match part {
                TemplatePart::Literal(v) => FlowValue::from(v.clone()),
                TemplatePart::Input(name) => context.resolve(&Reference::Input(name.clone()))?,
                TemplatePart::StepOutput { step_id, name } => {
                    context.resolve(&Reference::Output(step_id.clone(), name.clone()))?
                }
                TemplatePart::Coalesce(items) => items
                    .iter()
                    .find_map(|v| v.evaluate(context).ok())
                    .ok_or(if context.legacy() {
                        "none of the coalesce candidates were available at runtime"
                    } else {
                        "no available text candidate"
                    })?,
                TemplatePart::Calc(expr) if expr.mode() == ArithmeticMode::LegacyF64 => {
                    let value = legacy_calc(expr, context)?;
                    let text = if value.fract() == 0.0 && value.abs() < 1e15 {
                        (value as i64).to_string()
                    } else {
                        value.to_string()
                    };
                    FlowValue::from(text).taint(
                        expr.variables()
                            .any(|n| context.sensitive(&calc_reference(n))),
                    )
                }
                TemplatePart::Calc(expr) => evaluate_calc(expr, context)?,
            };
            sensitive |= if context.legacy() {
                value.is_legacy_sensitive()
            } else {
                value.is_sensitive()
            };
            result.push_str(&if context.legacy() {
                value.legacy_text()
            } else {
                value.as_text()
            });
        }
        Ok(FlowValue::from(result).taint(sensitive))
    }
}
fn legacy_calc(expr: &Expression, context: &dyn Resolver) -> Result<f64, String> {
    expr.evaluate(|name| {
        let value = context.resolve(&calc_reference(name))?;
        if context.legacy() {
            legacy_number(&value)
        } else {
            match value.value() {
                FlowValueKind::Int(_) | FlowValueKind::Decimal(_) | FlowValueKind::String(_) => {
                    value
                        .as_text()
                        .trim()
                        .parse::<f64>()
                        .map_err(|_| "calc requires a numeric value".into())
                }
                _ => Err("calc requires a numeric value".into()),
            }
        }
    })
    .map_err(|error| {
        if context.legacy() {
            error.to_string()
        } else {
            "legacy calculation failed".into()
        }
    })
}
fn legacy_number(value: &FlowValue) -> Result<f64, String> {
    let value = value.to_legacy_json();
    match &value {
        serde_json::Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| "number cannot convert to f64".to_owned()),
        serde_json::Value::String(s) => s
            .trim()
            .parse::<f64>()
            .map_err(|e| format!("cannot parse string '{s}' as number: {e}")),
        _ => Err(format!(
            "cannot use non-numeric value '{value:?}' in calculation"
        )),
    }
}
fn evaluate_calc(expr: &Expression, context: &dyn Resolver) -> Result<FlowValue, String> {
    let lookup = |name: &str| context.resolve(&calc_reference(name));
    let sensitive = expr
        .variables()
        .any(|n| context.sensitive(&calc_reference(n)));
    let result = match expr.mode() {
        ArithmeticMode::LegacyF64 if context.legacy() => FlowValue::from_legacy_json(
            expr.evaluate_legacy_json(|name| legacy_number(&context.resolve(&calc_reference(name))?))
                .map_err(|error| error.to_string())?
        ),
        ArithmeticMode::LegacyF64 => {
            let value = legacy_calc(expr, context)?;
            if value.fract() == 0.0 && value.abs() < 1e15 { FlowValue::from(value as i64) }
            else { FlowValue::from(value.to_string().parse::<BigDecimal>().expect("finite f64")) }
        }
        ArithmeticMode::Decimal(_) => FlowValue::from(expr.evaluate_decimal(|name| {
            match lookup(name)?.value() {
                FlowValueKind::Int(v) => Ok(BigDecimal::from(*v)),
                FlowValueKind::Decimal(v) => Ok(v.clone()),
                _ => Err("Decimal calc requires Int or Decimal; strings require explicit domain conversion".into()),
            }
        }).map_err(|_| "decimal calculation failed")?),
    };
    Ok(result.taint(sensitive))
}
impl ConditionExpr {
    pub(crate) fn evaluate(&self, context: &dyn Resolver) -> Result<bool, String> {
        Ok(match self {
            Self::And(items) => {
                for item in items {
                    if !item.evaluate(context)? {
                        return Ok(false);
                    }
                }
                true
            }
            Self::Or(items) => {
                for item in items {
                    if item.evaluate(context)? {
                        return Ok(true);
                    }
                }
                false
            }
            Self::Not(v) => !v.evaluate(context)?,
            Self::Eq(a, b) => equal_mode(
                &a.evaluate(context)?,
                &b.evaluate(context)?,
                context.legacy(),
            ),
            Self::Ne(a, b) => !equal_mode(
                &a.evaluate(context)?,
                &b.evaluate(context)?,
                context.legacy(),
            ),
            Self::Gt(a, b) => compare_mode(
                &a.evaluate(context)?,
                &b.evaluate(context)?,
                context.legacy(),
            )?
            .is_gt(),
            Self::Gte(a, b) => !compare_mode(
                &a.evaluate(context)?,
                &b.evaluate(context)?,
                context.legacy(),
            )?
            .is_lt(),
            Self::Lt(a, b) => compare_mode(
                &a.evaluate(context)?,
                &b.evaluate(context)?,
                context.legacy(),
            )?
            .is_lt(),
            Self::Lte(a, b) => !compare_mode(
                &a.evaluate(context)?,
                &b.evaluate(context)?,
                context.legacy(),
            )?
            .is_gt(),
            Self::In(a, b) => {
                let a = a.evaluate(context)?;
                match b.evaluate(context)?.value() {
                    FlowValueKind::Array(items) => {
                        items.iter().any(|b| equal_mode(&a, b, context.legacy()))
                    }
                    FlowValueKind::String(text) => text.contains(&if context.legacy() {
                        a.legacy_text()
                    } else {
                        a.as_text()
                    }),
                    _ => {
                        return Err(if context.legacy() {
                            "`in` condition expects an array or string on the right-hand side"
                        } else {
                            "in expects an array or string"
                        }
                        .into())
                    }
                }
            }
        })
    }
}
fn number(value: &FlowValueKind) -> Option<BigDecimal> {
    match value {
        FlowValueKind::Int(v) => Some((*v).into()),
        FlowValueKind::Decimal(v) => Some(v.clone()),
        FlowValueKind::String(v) => {
            let unsigned = v.strip_prefix(['+', '-']).unwrap_or(v);
            let mantissa = if let Some((m, e)) = unsigned.split_once(['e', 'E']) {
                let e = e.strip_prefix(['+', '-']).unwrap_or(e);
                if e.is_empty() || !e.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                m
            } else {
                unsigned
            };
            if !mantissa.bytes().any(|b| b.is_ascii_digit())
                || mantissa.bytes().filter(|b| *b == b'.').count() > 1
                || !mantissa.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            {
                return None;
            }
            v.parse().ok()
        }
        _ => None,
    }
}
fn equal(a: &FlowValue, b: &FlowValue) -> bool {
    if a.value() == b.value() {
        return true;
    }
    match (a.value(), b.value()) {
        (FlowValueKind::Bool(a), FlowValueKind::String(b))
        | (FlowValueKind::String(b), FlowValueKind::Bool(a)) => b.parse::<bool>().ok() == Some(*a),
        (FlowValueKind::Array(a), FlowValueKind::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b))
        }
        (FlowValueKind::Object(a), FlowValueKind::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| equal(a, b)))
        }
        (FlowValueKind::String(_), FlowValueKind::String(_)) => false,
        _ => number(a.value())
            .zip(number(b.value()))
            .is_some_and(|(a, b)| a == b),
    }
}
fn compare(a: &FlowValue, b: &FlowValue) -> Result<std::cmp::Ordering, String> {
    if let Some((a, b)) = number(a.value()).zip(number(b.value())) {
        return Ok(a.cmp(&b));
    }
    if let (FlowValueKind::String(a), FlowValueKind::String(b)) = (a.value(), b.value()) {
        return Ok(a.cmp(b));
    }
    Err("cannot compare these value types".into())
}

fn make_value(legacy: bool, kind: FlowValueKind) -> FlowValue {
    if legacy {
        FlowValue::legacy(kind)
    } else {
        FlowValue::new(kind)
    }
}
fn equal_mode(a: &FlowValue, b: &FlowValue, legacy: bool) -> bool {
    if legacy {
        crate::legacy_json::values_equal(&a.to_legacy_json(), &b.to_legacy_json())
    } else {
        equal(a, b)
    }
}
fn compare_mode(a: &FlowValue, b: &FlowValue, legacy: bool) -> Result<std::cmp::Ordering, String> {
    if legacy {
        crate::legacy_json::compare_values(&a.to_legacy_json(), &b.to_legacy_json())
    } else {
        compare(a, b)
    }
}
struct ScopedResolver<'a> {
    bindings: &'a BTreeMap<String, ValueReference>,
    parent: &'a dyn Resolver,
}
impl Resolver for ScopedResolver<'_> {
    fn legacy(&self) -> bool {
        self.parent.legacy()
    }
    fn resolve(&self, reference: &Reference) -> Result<FlowValue, String> {
        match reference {
            Reference::Input(name) | Reference::Symbol(name) => {
                if let Some(value) = self.bindings.get(name) {
                    value.evaluate(self.parent)
                } else if crate::is_builtin_variable(name) {
                    self.parent.resolve(&Reference::Input(name.clone()))
                } else {
                    Err(format!("parameter `{name}` is not bound"))
                }
            }
            Reference::Output(_, _) => {
                Err("outputs must be supplied through a parameter binding".into())
            }
        }
    }
    fn sensitive(&self, reference: &Reference) -> bool {
        match reference {
            Reference::Input(name) | Reference::Symbol(name) => {
                self.bindings.get(name).is_some_and(|value| {
                    let mut analysis = Analysis::default();
                    let _ = analysis.value(value, 0);
                    analysis.sensitive
                        || analysis.references.iter().any(|r| self.parent.sensitive(r))
                })
            }
            _ => false,
        }
    }
    fn inspection_sensitive(&self, reference: &Reference) -> bool {
        match reference {
            Reference::Input(name) | Reference::Symbol(name) => {
                self.bindings.get(name).is_some_and(|value| {
                    let mut analysis = Analysis::default();
                    let _ = analysis.value(value, 0);
                    analysis.sensitive
                        || analysis
                            .references
                            .iter()
                            .any(|r| self.parent.inspection_sensitive(r))
                })
            }
            _ => false,
        }
    }
    fn failures(&self) -> FlowValue {
        self.parent.failures()
    }
}
