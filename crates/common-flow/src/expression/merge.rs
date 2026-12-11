use super::{FlowValue, FlowValueKind, Resolver, ValueReference};
use std::collections::BTreeMap;

pub(super) fn evaluate(
    items: &[ValueReference],
    context: &dyn Resolver,
) -> Result<FlowValue, String> {
    let mut merged = BTreeMap::new();
    let mut sensitive = false;
    for (ix, item) in items.iter().enumerate() {
        let source = item
            .evaluate(context)
            .map_err(|e| format!("merge[{ix}]: {e}"))?;
        let FlowValueKind::Object(fields) = source.value() else {
            return Err(format!(
                "merge[{ix}]: expected Object, got {}",
                super::type_name(source.value())
            ));
        };
        sensitive |= source.is_sensitive();
        if let Some(budget) = context.budget() {
            budget
                .evaluation_operations(fields.len())
                .map_err(|e| format!("merge[{ix}]: {e}"))?;
        }
        merged.extend(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    Ok(FlowValue::new(FlowValueKind::Object(merged)).taint(sensitive))
}
