//! Pure array and object transforms. Locals extend the enclosing scope and share its budget.
use super::{
    budget::Budget, ConditionExpr, FlowValue, FlowValueKind, Reference, Resolver, ValueReference,
};
use std::borrow::Cow;

pub(super) enum Body<'a> {
    Map(&'a ValueReference),
    Filter(&'a ConditionExpr),
}

pub(super) fn evaluate(
    items: &ValueReference,
    names: (&str, Option<&str>),
    max_items: usize,
    body: Body<'_>,
    context: &dyn Resolver,
) -> Result<FlowValue, String> {
    let kind = match body {
        Body::Map(_) => "map",
        Body::Filter(_) => "filter",
    };
    let source = items
        .evaluate(context)
        .map_err(|e| format!("{kind}.items: {e}"))?;
    let (len, fields) = match source.value() {
        FlowValueKind::Array(items) => (items.len(), None),
        FlowValueKind::Object(fields) => (fields.len(), Some(fields)),
        other => {
            return Err(format!(
                "{kind}.items: expected Array or Object, got {}",
                super::type_name(other)
            ));
        }
    };
    if len > max_items {
        return Err(format!(
            "{kind}.items: input length {len} exceeds max_items {max_items}"
        ));
    }
    // Object members bind as {key, value} pairs in BTreeMap key order (#366).
    // Each entry is built only after its own operation is charged, so a failure
    // on one member does not clone the remaining members.
    let mut members = fields.map(|fields| fields.iter());
    let mut result = Vec::new();
    for index in 0..len {
        let field = match body {
            Body::Map(_) => "value",
            Body::Filter(_) => "where",
        };
        let at = |error| format!("{kind}.{field}[{index}]: {error}");
        if let Some(budget) = context.budget() {
            budget.evaluation_operations(1).map_err(at)?;
        }
        let item = match (members.as_mut(), source.value()) {
            (Some(members), _) => {
                let (key, value) = members.next().expect("member count checked above");
                let entry = FlowValue::new(FlowValueKind::Object(
                    [
                        ("key".to_string(), FlowValue::from(key.as_str())),
                        ("value".to_string(), value.clone()),
                    ]
                    .into(),
                ))
                .taint(source.is_sensitive());
                if let Some(budget) = context.budget() {
                    budget
                        .result(&entry)
                        .map_err(|e| format!("{kind}.items: {e}"))?;
                }
                Cow::Owned(entry)
            }
            (None, FlowValueKind::Array(items)) => Cow::Borrowed(&items[index]),
            (None, _) => unreachable!("non-object source is an array"),
        };
        let local = LocalResolver {
            parent: context,
            names,
            item: &item,
            index: FlowValue::from(index as i128).taint(source.is_sensitive()),
            sensitive: source.is_sensitive(),
        };
        match body {
            Body::Map(value) => result.push(value.evaluate(&local).map_err(at)?),
            Body::Filter(condition) => {
                if condition.evaluate(&local).map_err(at)? {
                    if let Some(budget) = context.budget() {
                        budget.result(&item).map_err(at)?;
                    }
                    // Move the pair we just built. Only borrowed array elements need a clone.
                    result.push(item.into_owned());
                }
            }
        }
    }
    Ok(FlowValue::new(FlowValueKind::Array(result)).taint(source.is_sensitive()))
}

struct LocalResolver<'a> {
    parent: &'a dyn Resolver,
    names: (&'a str, Option<&'a str>),
    item: &'a FlowValue,
    index: FlowValue,
    sensitive: bool,
}
impl LocalResolver<'_> {
    fn local(&self, reference: &Reference) -> Option<&FlowValue> {
        match reference {
            Reference::Input(name) | Reference::Symbol(name) if name == self.names.0 => {
                Some(self.item)
            }
            Reference::Input(name) | Reference::Symbol(name)
                if Some(name.as_str()) == self.names.1 =>
            {
                Some(&self.index)
            }
            _ => None,
        }
    }
}
impl Resolver for LocalResolver<'_> {
    fn fallback(&self, operator: super::Operator, result: super::DecisionResult) {
        self.parent.fallback(operator, result);
    }
    fn budget(&self) -> Option<&std::rc::Rc<Budget>> {
        self.parent.budget()
    }
    fn resolve(&self, reference: &Reference) -> Result<FlowValue, String> {
        if let Some(value) = self.local(reference) {
            Ok(value.clone().taint(self.sensitive))
        } else {
            self.parent.resolve(reference)
        }
    }
    fn sensitive(&self, reference: &Reference) -> bool {
        self.local(reference).map_or_else(
            || self.parent.sensitive(reference),
            |value| self.sensitive || value.is_sensitive(),
        )
    }
    fn inspection_sensitive(&self, reference: &Reference) -> bool {
        self.local(reference).map_or_else(
            || self.parent.inspection_sensitive(reference),
            |value| self.sensitive || value.is_sensitive(),
        )
    }
    fn failures(&self) -> FlowValue {
        self.parent.failures()
    }
}
