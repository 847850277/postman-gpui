//! One cumulative budget for an entire expression/condition containing a transform.
//! Resolver forwarding keeps lexical parameters, get defaults and nested transforms
//! in the same evaluation. Existing expressions without transforms keep their limits.
use super::{FlowValue, FlowValueKind, Reference, Resolver};
use std::cell::Cell;

const MAX_OPERATIONS: usize = 100_000;
const MAX_RESULT_NODES: usize = 1_000_000;
const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;

pub(crate) struct Budget {
    operations: Cell<usize>,
    nodes: Cell<usize>,
    bytes: Cell<usize>,
    error: Cell<Option<&'static str>>,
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

    pub(super) fn result(&self, value: &FlowValue) -> Result<(), String> {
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
    budget: Budget,
}

impl<'a> BudgetedResolver<'a> {
    pub(super) fn new(parent: &'a dyn Resolver) -> Self {
        Self {
            parent,
            budget: Budget::default(),
        }
    }
}

impl Resolver for BudgetedResolver<'_> {
    fn budget(&self) -> Option<&Budget> {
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

    fn evaluate(
        value: &V,
        operations: usize,
        nodes: usize,
        bytes: usize,
    ) -> Result<FlowValue, String> {
        value.evaluate(&BudgetedResolver {
            parent: &ConstantResolver,
            budget: Budget::new(operations, nodes, bytes),
        })
    }

    #[test]
    fn nested_merges_and_scoped_parameters_share_operations() {
        let empty = V::merge([]);
        let nested = V::merge([empty.clone(), empty.clone()]);
        assert!(evaluate(&nested, 3, 100, 100).is_ok());
        assert!(evaluate(&nested, 2, 100, 100)
            .unwrap_err()
            .contains("merge[1]: expression operation budget exceeded"));
        let scoped = V::Scope {
            bindings: [("part".into(), empty)].into(),
            value: Box::new(V::merge([V::input("part"), V::input("part")])),
        };
        assert!(evaluate(&scoped, 6, 100, 100).is_ok());
        assert!(evaluate(&scoped, 5, 100, 100)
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
        assert!(evaluate(&fallback, 3, 100, 100)
            .unwrap_err()
            .contains("get.default"));
        let candidate = V::coalesce([V::merge([V::merge([])]), V::literal(true)]);
        assert!(evaluate(&candidate, 2, 100, 100)
            .unwrap_err()
            .contains("operation budget"));
        let condition = ConditionExpr::Eq(V::merge([]), V::merge([]));
        let context = BudgetedResolver {
            parent: &ConstantResolver,
            budget: Budget::new(2, 100, 100),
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
}
