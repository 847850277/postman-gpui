//! Pure array and object transforms. Locals extend the enclosing scope and share its budget.
use super::{
    budget::Budget, ConditionExpr, FlowValue, FlowValueKind, Reference, Resolver, ValueReference,
};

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
    let entries: Vec<FlowValue>;
    let items: &[FlowValue] = match source.value() {
        FlowValueKind::Array(items) => items,
        FlowValueKind::Object(fields) => {
            if fields.len() > max_items {
                return Err(format!(
                    "{kind}.items: input length {} exceeds max_items {max_items}",
                    fields.len()
                ));
            }
            // Object members bind as {key, value} pairs in BTreeMap key order (#366).
            let mut built = Vec::with_capacity(fields.len());
            for (key, value) in fields {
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
                built.push(entry);
            }
            entries = built;
            &entries
        }
        other => {
            return Err(format!(
                "{kind}.items: expected Array or Object, got {}",
                super::type_name(other)
            ));
        }
    };
    if items.len() > max_items {
        return Err(format!(
            "{kind}.items: input length {} exceeds max_items {max_items}",
            items.len()
        ));
    }
    let mut result = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let field = match body {
            Body::Map(_) => "value",
            Body::Filter(_) => "where",
        };
        let at = |error| format!("{kind}.{field}[{index}]: {error}");
        if let Some(budget) = context.budget() {
            budget.evaluation_operations(1).map_err(at)?;
        }
        let local = LocalResolver {
            parent: context,
            names,
            item,
            index: FlowValue::from(index as i128).taint(source.is_sensitive()),
            sensitive: source.is_sensitive(),
        };
        match body {
            Body::Map(value) => result.push(value.evaluate(&local).map_err(at)?),
            Body::Filter(condition) => {
                if condition.evaluate(&local).map_err(at)? {
                    if let Some(budget) = context.budget() {
                        budget.result(item).map_err(at)?;
                    }
                    result.push(item.clone());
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
