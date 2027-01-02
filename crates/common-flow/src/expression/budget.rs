//! One cumulative budget and analysis cache per typed expression/condition.
//! Resolver forwarding keeps lexical parameters, get defaults and nested transforms
//! in the same evaluation. Static analysis also has a bounded working set.
use super::{
    Analysis, AnalyzedValue, ConditionExpr, FlowValue, FlowValueKind, Reference, Resolver,
    ValueReference,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

const MAX_OPERATIONS: usize = 100_000;
const MAX_RESULT_NODES: usize = 1_000_000;
const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;

#[cfg(test)]
thread_local! {
    // Count work across *all* budgets, so accidentally creating a fresh budget
    // inside the element loop cannot make the cache regression test pass.
    static ANALYSIS_VISITS: Cell<usize> = const { Cell::new(0) };
}

pub(crate) struct Budget {
    operations: Cell<usize>,
    nodes: Cell<usize>,
    bytes: Cell<usize>,
    error: Cell<Option<&'static str>>,
    analysis_nodes: Cell<usize>,
    analysis_bytes: Cell<usize>,
    // AST addresses are identities only, never dereferenced. This cache belongs
    // to one synchronous evaluation of an immutable AST, not to a session/plan.
    values: RefCell<BTreeMap<*const ValueReference, Rc<AnalyzedValue>>>,
    conditions: RefCell<BTreeSet<*const ConditionExpr>>,
    evaluation: Cell<bool>,
}

impl Default for Budget {
    fn default() -> Self {
        Self::new(MAX_OPERATIONS, MAX_RESULT_NODES, MAX_RESULT_BYTES)
    }
}

impl Budget {
    fn new(operations: usize, nodes: usize, bytes: usize) -> Self {
        Self {
            operations: Cell::new(operations),
            nodes: Cell::new(nodes),
            bytes: Cell::new(bytes),
            error: Cell::new(None),
            analysis_nodes: Cell::new(MAX_RESULT_NODES),
            analysis_bytes: Cell::new(MAX_RESULT_BYTES),
            values: RefCell::default(),
            conditions: RefCell::default(),
            evaluation: Cell::new(true),
        }
    }

    pub(super) fn exhausted(&self) -> bool {
        self.error.get().is_some()
    }

    pub(super) fn error(&self) -> Option<&'static str> {
        self.error.get()
    }

    fn spend(
        &self,
        remaining: &Cell<usize>,
        amount: usize,
        error: &'static str,
    ) -> Result<(), String> {
        if let Some(error) = self.error.get() {
            return Err(error.into());
        }
        if let Some(next) = remaining.get().checked_sub(amount) {
            remaining.set(next);
            Ok(())
        } else {
            self.error.set(Some(error));
            Err(error.into())
        }
    }

    pub(super) fn operations(&self, amount: usize) -> Result<(), String> {
        self.spend(
            &self.operations,
            amount,
            "expression operation budget exceeded",
        )
    }

    pub(super) fn evaluation_operations(&self, amount: usize) -> Result<(), String> {
        self.operations(if self.evaluation.get() { amount } else { 0 })
    }

    pub(super) fn analysis_node(&self) -> Result<(), String> {
        #[cfg(test)]
        ANALYSIS_VISITS.with(|visits| visits.set(visits.get() + 1));
        self.operations(1)?;
        self.spend(
            &self.analysis_nodes,
            1,
            "expression analysis node budget exceeded",
        )?;
        self.analysis_bytes(std::mem::size_of::<AnalyzedValue>())
    }

    pub(super) fn analysis_bytes(&self, amount: usize) -> Result<(), String> {
        self.spend(
            &self.analysis_bytes,
            amount,
            "expression analysis byte budget exceeded",
        )
    }

    pub(super) fn reference(&self, reference: &Reference) -> Result<(), String> {
        self.analysis_node()?;
        let bytes = match reference {
            Reference::Input(name) | Reference::Symbol(name) => name.len(),
            Reference::Output(step, name) => step.len().saturating_add(name.len()),
        };
        self.analysis_bytes(bytes)
    }

    pub(super) fn cached_value(&self, value: &ValueReference) -> Option<Rc<AnalyzedValue>> {
        self.values.borrow().get(&(value as *const _)).cloned()
    }

    pub(super) fn cache_value(&self, value: &ValueReference, facts: Rc<AnalyzedValue>) {
        self.values.borrow_mut().insert(value, facts);
    }

    pub(super) fn cache_condition(&self, condition: &ConditionExpr) {
        self.conditions.borrow_mut().insert(condition);
    }

    pub(super) fn analyze(
        self: &Rc<Self>,
        value: &ValueReference,
    ) -> Result<Rc<AnalyzedValue>, String> {
        self.operations(0)?; // Exhaustion is sticky, including on cache hits.
        if let Some(facts) = self.cached_value(value) {
            return Ok(facts);
        }
        let mut analysis = Analysis {
            budget: self.clone(),
            ..Default::default()
        };
        analysis.value(value, 0)?;
        Ok(self
            .cached_value(value)
            .expect("successful analysis caches the root"))
    }

    pub(super) fn analyze_condition(
        self: &Rc<Self>,
        condition: &ConditionExpr,
    ) -> Result<(), String> {
        self.operations(0)?;
        if !self.conditions.borrow().contains(&(condition as *const _)) {
            Analysis {
                budget: self.clone(),
                ..Default::default()
            }
            .condition(condition, 0)?;
        }
        Ok(())
    }

    pub(super) fn result(&self, value: &FlowValue) -> Result<(), String> {
        if !self.evaluation.get() {
            return self.operations(0);
        }
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            self.spend(&self.nodes, 1, "expression result node budget exceeded")?;
            let bytes = match value.value() {
                FlowValueKind::Null => 0,
                FlowValueKind::Bool(_) => 1,
                FlowValueKind::Int(_) => 16,
                FlowValueKind::Decimal(v) => usize::try_from(v.digits())
                    .unwrap_or(usize::MAX)
                    .saturating_add(16),
                FlowValueKind::String(v) => v.len(),
                FlowValueKind::Bytes(v) => v.len(),
                FlowValueKind::Timestamp { timezone, .. } => {
                    32 + timezone.as_ref().map_or(0, String::len)
                }
                FlowValueKind::Array(items) => {
                    self.pending_nodes(pending.len().saturating_add(items.len()))?;
                    pending.extend(items);
                    0
                }
                FlowValueKind::Object(fields) => {
                    self.pending_nodes(pending.len().saturating_add(fields.len()))?;
                    pending.extend(fields.values());
                    fields
                        .keys()
                        .fold(0usize, |size, key| size.saturating_add(key.len()))
                }
            };
            self.spend(&self.bytes, bytes, "expression result byte budget exceeded")?;
        }
        Ok(())
    }

    fn pending_nodes(&self, count: usize) -> Result<(), String> {
        if count > self.nodes.get() {
            // Check before growing the traversal stack; do not allocate beyond the limit.
            self.error
                .set(Some("expression result node budget exceeded"));
            return Err("expression result node budget exceeded".into());
        }
        Ok(())
    }
}

pub(super) struct BudgetedResolver<'a> {
    parent: &'a dyn Resolver,
    budget: Rc<Budget>,
}

impl<'a> BudgetedResolver<'a> {
    pub(super) fn new(parent: &'a dyn Resolver) -> Self {
        Self::with_budget(parent, Rc::default())
    }

    pub(super) fn with_budget(parent: &'a dyn Resolver, budget: Rc<Budget>) -> Self {
        Self { parent, budget }
    }

    pub(super) fn value(&self, value: &ValueReference) -> Result<FlowValue, String> {
        let facts = self.budget.analyze(value)?;
        self.parent.protect(facts.sensitive, &facts.references);
        self.budget.evaluation.set(facts.transforms);
        value.evaluate(self)
    }

    pub(super) fn condition(&self, condition: &ConditionExpr) -> Result<bool, String> {
        let mut analysis = Analysis {
            budget: self.budget.clone(),
            ..Default::default()
        };
        analysis.condition(condition, 0)?;
        self.parent
            .protect(analysis.sensitive, &analysis.references);
        self.budget.evaluation.set(analysis.transforms);
        condition.evaluate(self)
    }
}

impl Resolver for BudgetedResolver<'_> {
    fn fallback(&self, operator: super::Operator, result: super::DecisionResult) {
        self.parent.fallback(operator, result);
    }
    fn budget(&self) -> Option<&Rc<Budget>> {
        Some(&self.budget)
    }
    fn legacy(&self) -> bool {
        self.parent.legacy()
    }
    fn resolve(&self, reference: &Reference) -> Result<FlowValue, String> {
        self.parent.resolve(reference)
    }
    fn sensitive(&self, reference: &Reference) -> bool {
        self.parent.sensitive(reference)
    }
    fn inspection_sensitive(&self, reference: &Reference) -> bool {
        self.parent.inspection_sensitive(reference)
    }
    fn failures(&self) -> FlowValue {
        self.parent.failures()
    }
}

#[cfg(test)]
mod tests {
    use super::super::ConstantResolver;
    use super::*;
    use crate::{ConditionExpr, ValuePathSegment, ValueReference as V};

    #[test]
    fn legacy_analysis_uses_no_new_operations_nodes_bytes_or_cache() {
        use crate::{calc, TemplatePart, TextTemplate};
        let budget = Rc::new(Budget::new(0, 0, 0));
        budget.analysis_nodes.set(0);
        budget.analysis_bytes.set(0);
        let mut analysis = Analysis {
            legacy: true,
            budget: budget.clone(),
            ..Default::default()
        };
        let value = V::Scope {
            bindings: [("local".into(), V::input("outer"))].into(),
            value: Box::new(V::object([
                ("token", V::input("local")),
                (
                    "calculated",
                    V::Calc(calc::Expression::parse("local + 1").unwrap()),
                ),
                (
                    "text",
                    V::String(TextTemplate::parts([
                        TemplatePart::input("local"),
                        TemplatePart::Calc(calc::Expression::parse("local + 1").unwrap()),
                    ])),
                ),
            ])),
        };
        let condition = ConditionExpr::Eq(value, V::step_output("previous", "result"));
        analysis.condition(&condition, 0).unwrap();
        assert!(analysis.sensitive);
        assert_eq!(
            analysis.references,
            BTreeSet::from([
                Reference::Input("outer".into()),
                Reference::Output("previous".into(), "result".into()),
            ])
        );
        assert!(!budget.exhausted());
        assert_eq!(budget.operations.get(), 0);
        assert_eq!(budget.analysis_nodes.get(), 0);
        assert_eq!(budget.analysis_bytes.get(), 0);
        assert!(budget.values.borrow().is_empty());
        assert!(budget.conditions.borrow().is_empty());
        assert!(analysis.value(&V::literal(0_i64), 65).is_err());
        assert!(analysis.value(&V::coalesce([]), 0).is_err());
        assert!(Analysis {
            budget,
            ..Default::default()
        }
        .condition(&condition, 0)
        .is_err());
    }

    fn evaluate(
        value: &V,
        operations: usize,
        nodes: usize,
        bytes: usize,
    ) -> Result<FlowValue, String> {
        value.evaluate(&BudgetedResolver {
            parent: &ConstantResolver,
            budget: Rc::new(Budget::new(operations, nodes, bytes)),
        })
    }

    #[test]
    fn nested_merges_and_scoped_parameters_share_operations() {
        let empty = V::merge([]);
        let nested = V::merge([empty.clone(), empty.clone()]);
        assert!(evaluate(&nested, 6, 100, 100).is_ok());
        assert!(evaluate(&nested, 5, 100, 100)
            .unwrap_err()
            .contains("merge[1]: expression operation budget exceeded"));
        let scoped = V::Scope {
            bindings: [("part".into(), empty)].into(),
            value: Box::new(V::merge([V::input("part"), V::input("part")])),
        };
        let context = BudgetedResolver::new(&ConstantResolver);
        scoped.evaluate(&context).unwrap();
        let spent = MAX_OPERATIONS - context.budget.operations.get();
        assert!(evaluate(&scoped, spent, 100, 100).is_ok());
        assert!(evaluate(&scoped, spent - 1, 100, 100)
            .unwrap_err()
            .contains("operation budget"));
    }

    #[test]
    fn cumulative_results_count_overwritten_values_and_never_return_partial_results() {
        let item = V::object([("field", V::literal("text"))]);
        let merged = V::merge([item.clone(), item]);
        // Each operand fits by itself; their cumulative results do not.
        assert!(evaluate(&merged, 100, 7, 100)
            .unwrap_err()
            .contains("result node budget"));
        assert!(evaluate(&merged, 100, 100, 25)
            .unwrap_err()
            .contains("result byte budget"));
        assert!(evaluate(&merged, 100, 8, 35).is_ok());
    }

    #[test]
    fn get_defaults_conditions_and_coalesce_cannot_reset_or_swallow_exhaustion() {
        let fallback = V::get(
            V::object([] as [(&str, V); 0]),
            [ValuePathSegment::Key("missing".into())],
            Some(V::merge([])),
        );
        assert!(evaluate(&fallback, 6, 100, 100)
            .unwrap_err()
            .contains("get.default"));
        let candidate = V::coalesce([V::merge([V::merge([])]), V::literal(true)]);
        assert!(evaluate(&candidate, 2, 100, 100)
            .unwrap_err()
            .contains("operation budget"));
        let condition = ConditionExpr::Eq(V::merge([]), V::merge([]));
        let context = BudgetedResolver {
            parent: &ConstantResolver,
            budget: Rc::new(Budget::new(2, 100, 100)),
        };
        assert!(condition
            .evaluate(&context)
            .unwrap_err()
            .contains("operation budget"));
    }

    #[test]
    fn array_elements_nested_transforms_and_filter_predicates_share_one_budget() {
        let rows = V::literal(FlowValue::from_json(serde_json::json!([
            0, 1, 2, 3, 4, 5, 6, 7, 8, 9
        ])));
        let nested = V::map(
            rows.clone(),
            "outer",
            None,
            10,
            V::map(rows.clone(), "inner", None, 10, V::input("outer")),
        );
        assert!(evaluate(&nested, 1000, 10000, 100000).is_ok());
        let error = evaluate(&nested, 100, 10000, 100000).unwrap_err();
        assert!(
            error.contains("map.value[") && error.contains("operation budget"),
            "{error}"
        );
        assert!(evaluate(&nested, 1000, 100, 100000)
            .unwrap_err()
            .contains("node budget"));
        let repeated = V::map(rows.clone(), "item", None, 10, V::literal("x".repeat(100)));
        assert!(evaluate(&repeated, 1000, 10000, 500)
            .unwrap_err()
            .contains("byte budget"));
        let filter = V::filter(
            rows,
            "item",
            10,
            ConditionExpr::Eq(V::input("item"), V::literal(0i64)),
        );
        let error = evaluate(&filter, 10, 10000, 100000).unwrap_err();
        assert!(error.contains("filter.where[") && error.contains("operation budget"));
        for value in [nested, filter] {
            let fallback = V::coalesce([value, V::literal(true)]);
            assert!(evaluate(&fallback, 10, 10000, 100000)
                .unwrap_err()
                .contains("operation budget"));
        }
    }

    #[test]
    fn analysis_is_reused_across_elements_nested_predicates_and_lazy_parameters() {
        struct Rows(usize);
        impl Resolver for Rows {
            fn resolve(&self, reference: &Reference) -> Result<FlowValue, String> {
                assert_eq!(*reference, Reference::Input("rows".into()));
                Ok(FlowValue::from_json(serde_json::json!(vec![
                    vec![1, 2];
                    self.0
                ])))
            }
            fn sensitive(&self, _: &Reference) -> bool {
                false
            }
            fn failures(&self) -> FlowValue {
                unreachable!()
            }
        }
        let unused = V::array((0i64..16).map(V::literal));
        let predicate = ConditionExpr::Eq(
            V::coalesce([V::input("item"), unused.clone()]),
            V::input("item"),
        );
        let scoped = V::Scope {
            bindings: [(
                "p".into(),
                V::get(V::input("item"), [], Some(unused.clone())),
            )]
            .into(),
            value: Box::new(V::coalesce([V::input("p"), unused])),
        };
        let expr = V::map(
            V::input("rows"),
            "item",
            None,
            8,
            V::map(
                V::filter(V::input("item"), "item", 2, predicate),
                "item",
                None,
                2,
                scoped,
            ),
        );
        let mut previous_analysis = None;
        for count in [0, 1, 8] {
            let rows = Rows(count);
            let context = BudgetedResolver::new(&rows);
            let before = ANALYSIS_VISITS.with(Cell::get);
            context.budget.analyze(&expr).unwrap();
            let prepared = ANALYSIS_VISITS.with(Cell::get);
            let analyzed = (
                context.budget.analysis_nodes.get(),
                context.budget.analysis_bytes.get(),
                context.budget.values.borrow().len(),
                context.budget.conditions.borrow().len(),
            );
            let operations = context.budget.operations.get();
            if let Some(previous) = previous_analysis {
                assert_eq!(
                    operations, previous,
                    "analysis cost cannot depend on item count"
                );
            }
            previous_analysis = Some(operations);
            let value = expr.evaluate(&context).unwrap();
            assert_eq!(value.to_json(), serde_json::json!(vec![vec![1, 2]; count]));
            assert_eq!(
                analyzed,
                (
                    context.budget.analysis_nodes.get(),
                    context.budget.analysis_bytes.get(),
                    context.budget.values.borrow().len(),
                    context.budget.conditions.borrow().len(),
                ),
                "evaluation must not traverse or copy structural analysis again"
            );
            assert!(context.budget.operations.get() < operations);
            assert_eq!(ANALYSIS_VISITS.with(Cell::get), prepared);
            assert_eq!(expr.evaluate(&rows).unwrap(), value);
            assert_eq!(
                ANALYSIS_VISITS.with(Cell::get) - prepared,
                prepared - before,
                "the public evaluation path must prepare once, even without an existing budget"
            );
        }
    }

    #[test]
    fn unused_branches_stop_analysis_at_operation_node_and_byte_limits() {
        let unused = V::array((0i64..32).map(V::literal));
        for body in [
            V::coalesce([V::literal(true), unused.clone()]),
            V::get(V::literal(true), [], Some(unused)),
        ] {
            for expr in [
                V::map(
                    V::literal(FlowValue::from_json(serde_json::json!([]))),
                    "item",
                    None,
                    1,
                    body.clone(),
                ),
                V::filter(
                    V::literal(FlowValue::from_json(serde_json::json!([1]))),
                    "item",
                    1,
                    ConditionExpr::And(vec![
                        ConditionExpr::Or(vec![]),
                        ConditionExpr::Eq(body.clone(), V::literal(true)),
                    ]),
                ),
                V::map(
                    V::literal(FlowValue::from_json(serde_json::json!([[]]))),
                    "item",
                    None,
                    1,
                    V::map(V::input("item"), "item", None, 1, body.clone()),
                ),
            ] {
                for limit in ["operation", "analysis node", "analysis byte"] {
                    let context = BudgetedResolver::new(&ConstantResolver);
                    match limit {
                        "operation" => context.budget.operations.set(12),
                        "analysis node" => context.budget.analysis_nodes.set(12),
                        _ => context
                            .budget
                            .analysis_bytes
                            .set(12 * std::mem::size_of::<super::super::AnalyzedValue>()),
                    }
                    let error = expr.evaluate(&context).unwrap_err();
                    assert!(
                        error.contains(&format!("{limit} budget exceeded")),
                        "{error}"
                    );
                    assert!(
                        context.budget.values.borrow().len() <= 12,
                        "stop before walking the unused subtree"
                    );
                    assert!(context.budget.exhausted());
                }
            }
        }
    }

    #[test]
    fn arithmetic_and_text_parts_share_the_transform_budget() {
        use crate::{calc::Expression, TemplatePart, TextTemplate};
        let calc = Expression::parse("item + 1 + 2 + 3").unwrap();
        for body in [
            V::Calc(calc.clone()),
            V::String(TextTemplate::parts([TemplatePart::Calc(calc.clone())])),
        ] {
            let text_part = usize::from(matches!(body, V::String(_)));
            let expr = V::map(
                V::literal(FlowValue::from_json(serde_json::json!([1, 2, 3]))),
                "item",
                None,
                3,
                body,
            );
            let context = BudgetedResolver::new(&ConstantResolver);
            context.budget.analyze(&expr).unwrap();
            let before = context.budget.operations.get();
            expr.evaluate(&context).unwrap();
            // Map/source, then iteration + value + sensitivity + instructions
            // (and one text part for the template) for each element.
            assert_eq!(
                before - context.budget.operations.get(),
                2 + 3 * (3 + calc.instruction_count() + text_part)
            );
        }
        let expr = V::map(
            V::literal(FlowValue::from_json(serde_json::json!([0]))),
            "item",
            None,
            1,
            V::String(TextTemplate::parts(vec![
                TemplatePart::Literal(
                    "abcd".into()
                );
                3
            ])),
        );
        let context = BudgetedResolver::new(&ConstantResolver);
        context.budget.bytes.set(25); // 16 for the source Int, 9 for text parts.
        let error = expr.evaluate(&context).unwrap_err();
        assert!(
            error.contains("map.value[0]: expression result byte budget exceeded"),
            "{error}"
        );
        assert_eq!(
            context.budget.bytes.get(),
            1,
            "fail while appending parts, before building the full string"
        );
    }

    #[test]
    fn object_filter_charges_each_entry_before_testing_or_retaining_it() {
        let rows = V::literal(FlowValue::from_json(
            serde_json::json!({"a": null, "b": null}),
        ));
        let discarded = V::filter(rows.clone(), "entry", 2, ConditionExpr::Or(vec![]));
        // The source costs 3 nodes and 2 bytes. Each pair adds 3 nodes and 9
        // bytes ("key", "value" and the one-byte key), even if discarded.
        // The empty result adds one final node.
        assert_eq!(
            evaluate(&discarded, 100, 10, 20).unwrap().to_json(),
            serde_json::json!([])
        );
        assert_eq!(
            evaluate(&discarded, 100, 8, 100).unwrap_err(),
            "filter.items: expression result node budget exceeded"
        );
        assert_eq!(
            evaluate(&discarded, 100, 100, 19).unwrap_err(),
            "filter.items: expression result byte budget exceeded"
        );
        // Seven operations cover analysis, the source and the first predicate.
        // The next operation must fail before the second pair consumes bytes.
        assert_eq!(
            evaluate(&discarded, 7, 100, 11).unwrap_err(),
            "filter.where[1]: expression operation budget exceeded"
        );

        // The source and first pair fit, but retaining that pair also counts.
        let retained = V::filter(rows, "entry", 2, ConditionExpr::And(vec![]));
        assert_eq!(
            evaluate(&retained, 100, 6, 100).unwrap_err(),
            "filter.where[0]: expression result node budget exceeded"
        );
        assert_eq!(
            evaluate(&retained, 100, 100, 11).unwrap_err(),
            "filter.where[0]: expression result byte budget exceeded"
        );
    }

    #[test]
    fn object_budget_exhaustion_fails_without_a_partial_result() {
        let rows = V::literal(FlowValue::from_json(serde_json::json!({
            "a": "first", "b": "second", "c": "third"
        })));
        let mapped = V::map(rows.clone(), "entry", None, 10, V::input("entry"));
        assert_eq!(
            evaluate(&mapped, 1000, 10000, 100000).unwrap().to_json(),
            serde_json::json!([
                {"key":"a","value":"first"},
                {"key":"b","value":"second"},
                {"key":"c","value":"third"}
            ])
        );
        // Enough for the source and the first member, not for the whole object.
        let error = evaluate(&mapped, 11, 10000, 100000).unwrap_err();
        assert!(
            error.contains("map.value[1]") && error.contains("operation budget"),
            "{error}"
        );
        let error = evaluate(&mapped, 1000, 13, 100000).unwrap_err();
        assert!(
            error.contains("map.value[1]") && error.contains("node budget"),
            "{error}"
        );
        let filtered = V::filter(
            rows,
            "entry",
            10,
            ConditionExpr::Eq(V::literal(true), V::literal(true)),
        );
        let error = evaluate(&filtered, 11, 10000, 100000).unwrap_err();
        assert!(
            error.contains("filter.where[") && error.contains("operation budget"),
            "{error}"
        );
        for value in [mapped, filtered] {
            let fallback = V::coalesce([value, V::literal(true)]);
            assert!(evaluate(&fallback, 11, 10000, 100000)
                .unwrap_err()
                .contains("operation budget"));
        }
    }
}
