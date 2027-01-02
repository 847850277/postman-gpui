use crate::{
    calc::Expression,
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
/// Coalesce selects the first *available* value (including null).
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
    fn child(&self) -> Self {
        Self {
            scope_depth: self.scope_depth,
            budget: self.budget.clone(),
            references: BTreeSet::new(),
            sensitive: false,
            iteration_failures: false,
            transforms: false,
        }
    }
    fn reference(&mut self, reference: Reference) -> Result<(), String> {
        self.budget.reference(&reference)?;
        self.references.insert(reference);
        Ok(())
    }
    fn include(&mut self, facts: &AnalyzedValue) -> Result<(), String> {
        self.sensitive |= facts.sensitive;
        self.iteration_failures |= facts.iteration_failures;
        self.transforms |= facts.transforms;
        for reference in &facts.references {
            self.budget.reference(reference)?;
            self.references.insert(reference.clone());
        }
        Ok(())
    }
    fn calc(&mut self, expr: &Expression) -> Result<(), String> {
        self.budget.operations(expr.instruction_count())?;
        for name in expr.variables() {
            self.budget.analysis_bytes(name.len())?;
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
        self.budget.analysis_node()?;
        for part in &text.parts {
            self.budget.analysis_node()?;
            match part {
                TemplatePart::Literal(_) => {}
                TemplatePart::Input(name) => {
                    self.budget.analysis_bytes(name.len())?;
                    self.reference(Reference::Input(name.clone()))?;
                }
                TemplatePart::StepOutput { step_id, name } => {
                    self.budget
                        .analysis_bytes(step_id.len().saturating_add(name.len()))?;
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
        let cached = self.budget.cached_value(value);
        let facts = if let Some(facts) = cached {
            facts
        } else {
            self.budget.analysis_node()?;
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
                self.budget.analysis_bytes(name.len())?;
                self.reference(Reference::Input(name.clone()))?;
            }
            ValueReference::StepOutput { step_id, name } => {
                self.budget
                    .analysis_bytes(step_id.len().saturating_add(name.len()))?;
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
                    self.budget.operations(1)?;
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
            ValueReference::String(text) => self.text(text, depth + 1)?,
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
                    self.budget.analysis_bytes(key.len())?;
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
        if max_items == 0 {
            return Err("max_items must be positive".into());
        }
        for (field, name) in [("as", Some(names.0)), ("index_as", names.1)] {
            self.budget.analysis_bytes(name.map_or(0, str::len))?;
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
            self.budget.operations(1)?;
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
        self.budget.analysis_node()?;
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
        self.budget.cache_condition(expr);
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
        let Some(budget) = context.budget() else {
            return BudgetedResolver::new(context).value(self);
        };
        let taint = budget.analyze(self)?.sensitive(context)?;
        budget.evaluation_operations(1)?;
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
            Self::Array(items) => {
                let mut total_bytes = 0usize;
                let mut values = Vec::with_capacity(items.len());
                for (ix, v) in items.iter().enumerate() {
                    let evaluated = v
                        .evaluate(context)
                        .map_err(|e| at_expression(&format!("array[{ix}]"), e))?;
                    budget.array_element_bytes(&mut total_bytes, &evaluated)?;
                    values.push(evaluated);
                }
                FlowValue::new(FlowValueKind::Array(values))
            }
            Self::Object(fields) => FlowValue::new(FlowValueKind::Object(
                fields
                    .iter()
                    .map(|(k, v)| {
                        Ok((
                            k.clone(),
                            v.evaluate(context).map_err(|e| {
                                at_expression(&format!("object.{}", get::diagnostic_key(k)), e)
                            })?,
                        ))
                    })
                    .collect::<Result<_, String>>()?,
            )),
        };
        budget.result(&value)?;
        let preserve_granularity = matches!(
            self,
            Self::Literal(_)
                | Self::Input(_)
                | Self::Array(_)
                | Self::Object(_)
                | Self::Scope { .. }
        );
        let taint = if preserve_granularity {
            taint && !value.is_sensitive()
        } else {
            taint
        };
        Ok(value.taint(taint))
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
pub(crate) fn at_expression(field: &str, error: String) -> String {
    format!("{field}: {error}")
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
                    "no available text candidate",
                )?,
                TemplatePart::Calc(expr) => evaluate_calc(expr, context)?,
            };
            if let Some(budget) = context.budget() {
                // Bound intermediate parts before appending repeated parameters
                // or locals to the growing string, not only the final string.
                budget.result(&value)?;
            }
            sensitive |= value.is_sensitive();
            result.push_str(&value.as_text());
        }
        Ok(FlowValue::from(result).taint(sensitive))
    }
}
fn evaluate_calc(expr: &Expression, context: &dyn Resolver) -> Result<FlowValue, String> {
    if let Some(budget) = context.budget() {
        budget.evaluation_operations(expr.instruction_count())?;
    }
    let lookup = |name: &str| context.resolve(&calc_reference(name));
    // Typed values/text already use cached conservative dependency analysis.
    // Do not rescan the arithmetic AST for sensitivity on every array element.
    Ok(FlowValue::from(
        expr.evaluate_decimal(|name| match lookup(name)?.value() {
            FlowValueKind::Int(v) => Ok(BigDecimal::from(*v)),
            FlowValueKind::Decimal(v) => Ok(v.clone()),
            _ => Err(
                "Decimal calc requires Int or Decimal; strings require explicit domain conversion"
                    .into(),
            ),
        })
        .map_err(|_| {
            context
                .budget()
                .and_then(|budget| budget.error())
                .unwrap_or("decimal calculation failed")
        })?,
    ))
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
        let Some(budget) = context.budget() else {
            return BudgetedResolver::new(context).condition(self);
        };
        budget.analyze_condition(self)?;
        budget.evaluation_operations(1)?;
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
            Self::Eq(a, b) => equal(&a.evaluate(context)?, &b.evaluate(context)?),
            Self::Ne(a, b) => !equal(&a.evaluate(context)?, &b.evaluate(context)?),
            Self::Gt(a, b) => compare(&a.evaluate(context)?, &b.evaluate(context)?)?.is_gt(),
            Self::Gte(a, b) => !compare(&a.evaluate(context)?, &b.evaluate(context)?)?.is_lt(),
            Self::Lt(a, b) => compare(&a.evaluate(context)?, &b.evaluate(context)?)?.is_lt(),
            Self::Lte(a, b) => !compare(&a.evaluate(context)?, &b.evaluate(context)?)?.is_gt(),
            Self::In(a, b) => {
                let a = a.evaluate(context)?;
                match b.evaluate(context)?.value() {
                    FlowValueKind::Array(items) => items.iter().any(|b| equal(&a, b)),
                    FlowValueKind::String(text) => text.contains(&a.as_text()),
                    _ => return Err("in expects an array or string".into()),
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
