use crate::{
    calc::{ArithmeticMode, Expression},
    observation::{DecisionError, DecisionResult, Operator},
    FlowValue, FlowValueKind,
};
use bigdecimal::BigDecimal;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

mod budget;
mod get;
mod merge;
mod transform;
use budget::{Budget, BudgetedResolver};
pub use get::ValuePathSegment;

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
    Coalesce(Vec<ValueReference>),
    String(TextTemplate),
    Array(Vec<ValueReference>),
    Object(BTreeMap<String, ValueReference>),
    /// Shallow, left-to-right object merge. Empty input produces an empty object.
    Merge(Vec<ValueReference>),
    /// Map array elements or object entries with item/index bindings in `value` only.
    Map(Box<MapExpression>),
    /// Filter array elements or object entries. A predicate error fails the expression.
    Filter(Box<FilterExpression>),
    /// Read a static object/array path, preserving the selected value's type.
    /// The default handles missing keys and indices only, and is evaluated lazily.
    Get {
        value: Box<ValueReference>,
        path: Vec<ValuePathSegment>,
        default: Option<Box<ValueReference>>,
    },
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

/// Mapping configuration, boxed to keep ordinary expressions and plans compact.
#[derive(Debug, Clone, PartialEq)]
pub struct MapExpression {
    pub items: ValueReference,
    pub item_name: String,
    pub index_name: Option<String>,
    pub max_items: usize,
    pub value: ValueReference,
}

/// Filtering configuration with a lexical item binding in the predicate.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterExpression {
    pub items: ValueReference,
    pub item_name: String,
    pub max_items: usize,
    pub condition: ConditionExpr,
}

pub type JsonTemplate = ValueReference;
impl ValueReference {
    pub(crate) fn operator(&self) -> Operator {
        match self {
            Self::StepOutput { .. } => Operator::Output,
            Self::Get { .. } => Operator::Get,
            Self::Scope { .. } => Operator::Scope,
            Self::IterationFailures => Operator::IterationFailures,
            Self::String(_) => Operator::Text,
            Self::Input(_) => Operator::Input,
            Self::Literal(_) => Operator::Literal,
            Self::Coalesce(_) => Operator::Coalesce,
            Self::Array(_) => Operator::Array,
            Self::Object(_) => Operator::Object,
            Self::Merge(_) => Operator::Merge,
            Self::Map(_) => Operator::Map,
            Self::Filter(_) => Operator::Filter,
            Self::Calc(_) => Operator::Calc,
        }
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
    pub fn merge(items: impl IntoIterator<Item = Self>) -> Self {
        Self::Merge(items.into_iter().collect())
    }
    pub fn map(
        items: Self,
        item_name: impl Into<String>,
        index_name: Option<String>,
        max_items: usize,
        value: Self,
    ) -> Self {
        Self::Map(Box::new(MapExpression {
            items,
            item_name: item_name.into(),
            index_name,
            max_items,
            value,
        }))
    }
    pub fn filter(
        items: Self,
        item_name: impl Into<String>,
        max_items: usize,
        condition: ConditionExpr,
    ) -> Self {
        Self::Filter(Box::new(FilterExpression {
            items,
            item_name: item_name.into(),
            max_items,
            condition,
        }))
    }
    pub fn get(
        value: Self,
        path: impl IntoIterator<Item = ValuePathSegment>,
        default: Option<Self>,
    ) -> Self {
        Self::Get {
            value: Box::new(value),
            path: path.into_iter().collect(),
            default: default.map(Box::new),
        }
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
        BudgetedResolver::with_budget(&ConstantResolver, analysis.budget)
            .value(self)
            .ok()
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
    pub(crate) iteration_failures: bool,
    pub(crate) transforms: bool,
    pub(crate) budget: Rc<Budget>,
}

// Only structural facts are cached. Resolving their sensitivity must still use
// the current lexical bindings, which can differ on every iteration.
struct AnalyzedValue {
    references: BTreeSet<Reference>,
    sensitive: bool,
    iteration_failures: bool,
    transforms: bool,
}
impl AnalyzedValue {
    fn sensitive(&self, context: &dyn Resolver) -> Result<bool, String> {
        if self.sensitive {
            return Ok(true);
        }
        for reference in &self.references {
            if let Some(budget) = context.budget() {
                budget.operations(1)?;
            }
            let sensitive = context.sensitive(reference);
            if let Some(budget) = context.budget() {
                budget.operations(0)?;
            }
            if sensitive {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
impl Analysis {
    // V1 retains its original per-expression depth/token limits. The aggregate
    // analysis budgets belong to typed expressions, including unused branches.
    fn account(&self, work: impl FnOnce(&Budget) -> Result<(), String>) -> Result<(), String> {
        if self.legacy {
            Ok(())
        } else {
            work(&self.budget)
        }
    }
    fn child(&self) -> Self {
        Self {
            legacy: self.legacy,
            scope_depth: self.scope_depth,
            budget: self.budget.clone(),
            references: BTreeSet::new(),
            sensitive: false,
            iteration_failures: false,
            transforms: false,
        }
    }
    fn reference(&mut self, reference: Reference) -> Result<(), String> {
        self.account(|budget| budget.reference(&reference))?;
        self.references.insert(reference);
        Ok(())
    }
    fn include(&mut self, facts: &AnalyzedValue) -> Result<(), String> {
        self.sensitive |= facts.sensitive;
        self.iteration_failures |= facts.iteration_failures;
        self.transforms |= facts.transforms;
        for reference in &facts.references {
            self.account(|budget| budget.reference(reference))?;
            self.references.insert(reference.clone());
        }
        Ok(())
    }
    fn calc(&mut self, expr: &Expression) -> Result<(), String> {
        self.account(|budget| budget.operations(expr.instruction_count()))?;
        for name in expr.variables() {
            self.account(|budget| budget.analysis_bytes(name.len()))?;
            self.reference(calc_reference(name))?;
        }
        Ok(())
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
        self.account(Budget::analysis_node)?;
        for part in &text.parts {
            self.account(Budget::analysis_node)?;
            match part {
                TemplatePart::Literal(_) => {}
                TemplatePart::Input(name) => {
                    self.account(|budget| budget.analysis_bytes(name.len()))?;
                    self.reference(Reference::Input(name.clone()))?;
                }
                TemplatePart::StepOutput { step_id, name } => {
                    self.account(|budget| {
                        budget.analysis_bytes(step_id.len().saturating_add(name.len()))
                    })?;
                    self.reference(Reference::Output(step_id.clone(), name.clone()))?;
                }
                TemplatePart::Calc(expr) => self.calc(expr)?,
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
        if self.legacy {
            return self.visit_value(value, depth);
        }
        let cached = self.budget.cached_value(value);
        let facts = if let Some(facts) = cached {
            facts
        } else {
            self.account(Budget::analysis_node)?;
            let mut node = self.child();
            node.visit_value(value, depth)?;
            let facts = Rc::new(AnalyzedValue {
                references: node.references,
                sensitive: node.sensitive,
                iteration_failures: node.iteration_failures,
                transforms: node.transforms,
            });
            self.budget.cache_value(value, facts.clone());
            facts
        };
        self.include(&facts)
    }
    fn visit_value(&mut self, value: &ValueReference, depth: usize) -> Result<(), String> {
        match value {
            ValueReference::Literal(value) => self.sensitive |= value.is_sensitive(),
            ValueReference::Input(name) => {
                self.account(|budget| budget.analysis_bytes(name.len()))?;
                self.reference(Reference::Input(name.clone()))?;
            }
            ValueReference::StepOutput { step_id, name } => {
                self.account(|budget| {
                    budget.analysis_bytes(step_id.len().saturating_add(name.len()))
                })?;
                self.reference(Reference::Output(step_id.clone(), name.clone()))?;
            }
            ValueReference::Scope { bindings, value } => {
                Self::depth(self.scope_depth + 1)?;
                self.scope_depth += 1;
                for binding in bindings.values() {
                    self.value(binding, 0)?;
                }
                let mut inner = self.child();
                inner.value(value, depth)?;
                self.scope_depth -= 1;
                self.sensitive |= inner.sensitive;
                self.iteration_failures |= inner.iteration_failures;
                self.transforms |= inner.transforms;
                for reference in inner.references {
                    self.account(|budget| budget.operations(1))?;
                    match &reference {
                        Reference::Input(name) | Reference::Symbol(name)
                            if bindings.contains_key(name) => {}
                        Reference::Input(name) | Reference::Symbol(name)
                            if crate::is_builtin_variable(name) =>
                        {
                            self.reference(reference)?;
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
            ValueReference::Map(map) => {
                self.transform(
                    &map.items,
                    (&map.item_name, map.index_name.as_deref()),
                    map.max_items,
                    depth,
                    |inner| {
                        inner
                            .value(&map.value, depth + 1)
                            .map_err(|e| format!("value: {e}"))
                    },
                )
                .map_err(|e| format!("map.{e}"))?;
            }
            ValueReference::Filter(filter) => {
                self.transform(
                    &filter.items,
                    (&filter.item_name, None),
                    filter.max_items,
                    depth,
                    |inner| {
                        inner
                            .condition(&filter.condition, depth + 1)
                            .map_err(|e| format!("where: {e}"))
                    },
                )
                .map_err(|e| format!("filter.{e}"))?;
            }
            ValueReference::Get { value, default, .. } => {
                self.value(value, depth + 1)?;
                if let Some(default) = default {
                    self.value(default, depth + 1)?;
                }
            }
            ValueReference::Calc(expr) => self.calc(expr)?,
            ValueReference::String(text) => {
                self.text(text, if self.legacy { 0 } else { depth + 1 })?
            }
            ValueReference::Array(items)
            | ValueReference::Coalesce(items)
            | ValueReference::Merge(items) => {
                self.transforms |= matches!(value, ValueReference::Merge(_));
                if matches!(value, ValueReference::Coalesce(_)) && items.is_empty() {
                    return Err("coalesce requires at least one candidate".into());
                }
                for item in items {
                    self.value(item, depth + 1)?;
                }
            }
            ValueReference::Object(fields) => {
                for (key, value) in fields {
                    self.account(|budget| budget.analysis_bytes(key.len()))?;
                    self.sensitive |= crate::inspection::sensitive_name(key);
                    self.value(value, depth + 1)?;
                }
            }
        }
        Ok(())
    }
    fn transform(
        &mut self,
        items: &ValueReference,
        names: (&str, Option<&str>),
        max_items: usize,
        depth: usize,
        body: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.legacy {
            return Err("array transforms require typed expressions".into());
        }
        if max_items == 0 {
            return Err("max_items must be positive".into());
        }
        for (field, name) in [("as", Some(names.0)), ("index_as", names.1)] {
            self.account(|budget| budget.analysis_bytes(name.map_or(0, str::len)))?;
            if name.is_some_and(|name| name.trim().is_empty() || crate::is_builtin_variable(name)) {
                return Err(format!(
                    "{field}: binding must be nonempty and cannot shadow a built-in"
                ));
            }
        }
        if names.1 == Some(names.0) {
            return Err("index_as: item and index bindings must be distinct".into());
        }
        self.transforms = true;
        // Items resolve in the enclosing scope; only the body sees the bindings.
        self.value(items, depth + 1)
            .map_err(|e| format!("items: {e}"))?;
        let mut inner = self.child();
        body(&mut inner)?;
        self.sensitive |= inner.sensitive;
        self.iteration_failures |= inner.iteration_failures;
        for reference in inner.references {
            self.account(|budget| budget.operations(1))?;
            if !matches!(&reference, Reference::Input(name) | Reference::Symbol(name)
                if name == names.0 || Some(name.as_str()) == names.1)
            {
                self.reference(reference)?;
            }
        }
        Ok(())
    }
    pub(crate) fn condition(&mut self, expr: &ConditionExpr, depth: usize) -> Result<(), String> {
        Self::depth(depth)?;
        self.account(Budget::analysis_node)?;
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
        if !self.legacy {
            self.budget.cache_condition(expr);
        }
        Ok(())
    }
}
pub(crate) fn calc_reference(name: &str) -> Reference {
    Reference::Symbol(name.into())
}
pub(crate) trait Resolver {
    fn fallback(&self, _operator: Operator, _result: DecisionResult) {}
    fn protect(&self, _sensitive: bool, _references: &BTreeSet<Reference>) {}
    fn budget(&self) -> Option<&Rc<Budget>> {
        None
    }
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
            let Some(budget) = context.budget() else {
                return BudgetedResolver::new(context).value(self);
            };
            budget.analyze(self)?.sensitive(context)?
        };
        if let Some(budget) = context.budget() {
            budget.evaluation_operations(1)?;
        }
        let value = match self {
            Self::Literal(v) => v.clone(),
            Self::Input(name) => context.resolve(&Reference::Input(name.clone()))?,
            Self::StepOutput { step_id, name } => {
                context.resolve(&Reference::Output(step_id.clone(), name.clone()))?
            }
            Self::IterationFailures => context.failures(),
            Self::Merge(items) => merge::evaluate(items, context)?,
            Self::Map(map) => transform::evaluate(
                &map.items,
                (&map.item_name, map.index_name.as_deref()),
                map.max_items,
                transform::Body::Map(&map.value),
                context,
            )?,
            Self::Filter(filter) => transform::evaluate(
                &filter.items,
                (&filter.item_name, None),
                filter.max_items,
                transform::Body::Filter(&filter.condition),
                context,
            )?,
            Self::Get {
                value,
                path,
                default,
            } => {
                let result = value
                    .evaluate(context)
                    .map_err(|e| format!("get.value: {e}"))
                    .and_then(|v| get::evaluate(&v, path, default.as_deref(), context));
                if default.is_some() && result.is_err() {
                    context.fallback(
                        Operator::Get,
                        DecisionResult::Error(DecisionError::Evaluation),
                    );
                }
                result?
            }
            Self::Scope { bindings, value } => value.evaluate(&ScopedResolver {
                bindings,
                parent: context,
            })?,
            Self::Coalesce(items) => first_available(
                items.iter().map(|v| v.evaluate(context)),
                context,
                "none of the coalesce candidates were available at runtime",
            )?,
            Self::String(text) => text.evaluate(context)?,
            Self::Calc(expr) => evaluate_calc(expr, context)?,
            Self::Array(items) => make_value(
                context.legacy(),
                FlowValueKind::Array(
                    items
                        .iter()
                        .enumerate()
                        .map(|(ix, v)| {
                            v.evaluate(context)
                                .map_err(|e| at_expression(context, &format!("array[{ix}]"), e))
                        })
                        .collect::<Result<_, _>>()?,
                ),
            ),
            Self::Object(fields) => make_value(
                context.legacy(),
                FlowValueKind::Object(
                    fields
                        .iter()
                        .map(|(k, v)| {
                            Ok((
                                k.clone(),
                                v.evaluate(context).map_err(|e| {
                                    at_expression(
                                        context,
                                        &format!("object.{}", get::diagnostic_key(k)),
                                        e,
                                    )
                                })?,
                            ))
                        })
                        .collect::<Result<_, String>>()?,
                ),
            ),
        };
        if let Some(budget) = context.budget() {
            budget.result(&value)?;
        }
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
fn first_available(
    values: impl IntoIterator<Item = Result<FlowValue, String>>,
    context: &dyn Resolver,
    unavailable: &str,
) -> Result<FlowValue, String> {
    for (index, value) in values.into_iter().enumerate() {
        match value {
            Ok(value) => {
                context.fallback(Operator::Coalesce, DecisionResult::Selected(index));
                return Ok(value);
            }
            Err(error) if context.budget().is_some_and(|budget| budget.exhausted()) => {
                context.fallback(
                    Operator::Coalesce,
                    DecisionResult::Error(DecisionError::Budget),
                );
                return Err(error);
            }
            Err(_) => (),
        }
    }
    context.fallback(
        Operator::Coalesce,
        DecisionResult::Error(DecisionError::Unavailable),
    );
    Err(unavailable.into())
}
pub(crate) fn at_expression(context: &dyn Resolver, field: &str, error: String) -> String {
    if context.legacy() {
        error
    } else {
        format!("{field}: {error}")
    }
}
impl TextTemplate {
    fn evaluate(&self, context: &dyn Resolver) -> Result<FlowValue, String> {
        let mut result = String::new();
        let mut sensitive = false;
        for part in &self.parts {
            if let Some(budget) = context.budget() {
                budget.evaluation_operations(1)?;
            }
            let value = match part {
                TemplatePart::Literal(v) => FlowValue::from(v.clone()),
                TemplatePart::Input(name) => context.resolve(&Reference::Input(name.clone()))?,
                TemplatePart::StepOutput { step_id, name } => {
                    context.resolve(&Reference::Output(step_id.clone(), name.clone()))?
                }
                TemplatePart::Coalesce(items) => first_available(
                    items.iter().map(|v| v.evaluate(context)),
                    context,
                    if context.legacy() {
                        "none of the coalesce candidates were available at runtime"
                    } else {
                        "no available text candidate"
                    },
                )?,
                TemplatePart::Calc(expr) if expr.mode() == ArithmeticMode::LegacyF64 => {
                    if let Some(budget) = context.budget() {
                        budget.evaluation_operations(expr.instruction_count())?;
                    }
                    let value = legacy_calc(expr, context)?;
                    let text = if value.fract() == 0.0 && value.abs() < 1e15 {
                        (value as i64).to_string()
                    } else {
                        value.to_string()
                    };
                    FlowValue::from(text).taint(
                        context.legacy()
                            && expr
                                .variables()
                                .any(|n| context.sensitive(&calc_reference(n))),
                    )
                }
                TemplatePart::Calc(expr) => evaluate_calc(expr, context)?,
            };
            if let Some(budget) = context.budget() {
                // Bound intermediate parts before appending repeated parameters
                // or locals to the growing string, not only the final string.
                budget.result(&value)?;
            }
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
        if let Some(error) = context.budget().and_then(|budget| budget.error()) {
            error.into()
        } else if context.legacy() {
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
    if let Some(budget) = context.budget() {
        budget.evaluation_operations(expr.instruction_count())?;
    }
    let lookup = |name: &str| context.resolve(&calc_reference(name));
    // Typed values/text already use cached conservative dependency analysis.
    // Do not rescan the arithmetic AST for sensitivity on every array element.
    let sensitive = context.legacy()
        && expr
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
        }).map_err(|_| context.budget().and_then(|budget| budget.error()).unwrap_or("decimal calculation failed"))?),
    };
    Ok(result.taint(sensitive))
}
impl ConditionExpr {
    pub(crate) fn operator(&self) -> Operator {
        match self {
            Self::Eq(..) => Operator::Eq,
            Self::Ne(..) => Operator::Ne,
            Self::Gt(..) => Operator::Gt,
            Self::Gte(..) => Operator::Gte,
            Self::Lt(..) => Operator::Lt,
            Self::Lte(..) => Operator::Lte,
            Self::In(..) => Operator::In,
            Self::And(..) => Operator::And,
            Self::Or(..) => Operator::Or,
            Self::Not(..) => Operator::Not,
        }
    }

    pub(crate) fn evaluate(&self, context: &dyn Resolver) -> Result<bool, String> {
        if !context.legacy() {
            let Some(budget) = context.budget() else {
                return BudgetedResolver::new(context).condition(self);
            };
            budget.analyze_condition(self)?;
        }
        if let Some(budget) = context.budget() {
            budget.evaluation_operations(1)?;
        }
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
    fn fallback(&self, operator: Operator, result: DecisionResult) {
        self.parent.fallback(operator, result);
    }
    fn budget(&self) -> Option<&Rc<Budget>> {
        self.parent.budget()
    }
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
                    if let Some(budget) = self.budget() {
                        // The budget records failures. Taint conservatively until
                        // evaluation propagates the sticky error, never a value.
                        return budget
                            .analyze(value)
                            .and_then(|facts| facts.sensitive(self.parent))
                            .unwrap_or(true);
                    }
                    let mut analysis = Analysis::default();
                    analysis.value(value, 0).is_err()
                        || analysis.sensitive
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

fn type_name(value: &FlowValueKind) -> &'static str {
    match value {
        FlowValueKind::Null => "Null",
        FlowValueKind::Bool(_) => "Bool",
        FlowValueKind::Int(_) => "Int",
        FlowValueKind::Decimal(_) => "Decimal",
        FlowValueKind::String(_) => "String",
        FlowValueKind::Bytes(_) => "Bytes",
        FlowValueKind::Array(_) => "Array",
        FlowValueKind::Object(_) => "Object",
        FlowValueKind::Timestamp { .. } => "Timestamp",
    }
}
