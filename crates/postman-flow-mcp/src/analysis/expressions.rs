use super::{position::within, steps::output_key, *};
use kernel::calc::Expression;

impl View<'_> {
    pub(super) fn dependency(
        &mut self,
        producer: Option<&Rc<Candidate>>,
        syntax: Syntax,
        path: &str,
        id: Option<&str>,
        conditional: bool,
    ) -> bool {
        let Some(producer) = producer else {
            if !self.report.graph.valid
                && self.position.is_none()
                && self.report.unresolved.len() < MAX_DIAGNOSTICS
                && !self.report.unresolved.iter().any(|s| s == path)
                && multi::safe_field_path(path) == path
                && self.source.field_origin(path).is_some()
            {
                self.report.unresolved.push(path.to_owned());
            }
            return true;
        };
        if self.report.graph.valid
            && self.position.is_none()
            && self
                .focus
                .is_none_or(|s| Some(s) == id || Some(s) == producer.origin.step_id.as_deref())
        {
            if self.report.graph.dependencies.len() < MAX_EDGES {
                self.report.graph.dependencies.push(Dependency {
                    producer: producer.at_use(syntax),
                    consumer: self.site(path, id),
                    conditional: conditional || producer.conditional,
                });
            } else {
                self.report.graph.truncated = true;
            }
        }
        producer.sensitive
    }

    // Return conservative sensitivity for collection item/index bindings.
    // Only descend through DSL operators. Literal objects, get paths, SQL,
    // header text and arbitrary map keys are never interpreted as references.
    pub(super) fn expr(
        &mut self,
        expr: &Value,
        path: &str,
        frame: &mut Frame,
        id: Option<&str>,
        conditional: bool,
    ) -> bool {
        let Some(fields) = expr.as_object() else {
            return false;
        };
        if let Some(name) = expr["input"].as_str() {
            return self.dependency(
                frame.inputs.get(name),
                Syntax::Expression,
                path,
                id,
                conditional,
            );
        }
        if let Some((step, output)) = output_key(expr).or_else(|| output_key(&expr["output"])) {
            return self.dependency(
                frame.outputs.get(&(step.into(), output.into())),
                Syntax::Expression,
                path,
                id,
                conditional,
            );
        }
        let Some((tag, body)) = fields.iter().next() else {
            return false;
        };
        let base = format!("{path}.{tag}");
        let mut sensitive = false;
        match tag.as_str() {
            "literal" => sensitive = kernel::FlowValue::from_json(body.clone()).is_sensitive(),
            "typed" => {
                sensitive =
                    kernel::FlowValue::from_typed_json(body.clone()).is_ok_and(|v| v.is_sensitive())
            }
            "calc" => {
                if self.position.as_ref().is_some_and(|p| p.field == base) {
                    self.snapshot(frame, id, Syntax::Calc);
                }
                let source = body.as_str().unwrap_or_default();
                let parsed = if self.legacy {
                    Expression::parse(source)
                } else {
                    Expression::parse_decimal(source, Default::default())
                };
                if let Ok(calc) = parsed {
                    for name in calc.variables() {
                        // A lexical name containing a dot wins over step.output.
                        let producer = frame.inputs.get(name).or_else(|| {
                            let (step, output) = name.split_once('.')?;
                            frame.outputs.get(&(step.into(), output.into()))
                        });
                        sensitive |=
                            self.dependency(producer, Syntax::Calc, &base, id, conditional);
                    }
                }
            }
            "map" | "filter" => {
                let field = if tag == "map" { "value" } else { "where" };
                let inner = format!("{base}.{field}");
                let items = format!("{base}.items");
                sensitive = self.expr(&body["items"], &items, frame, id, conditional);
                let mut previous = Vec::new();
                for (key, kind, shape) in [
                    ("as", "collection_item", "unknown"),
                    ("index_as", "collection_index", "integer"),
                ] {
                    if let Some(name) = body[key].as_str() {
                        let binding = self.site(&format!("{base}.{key}"), id);
                        let old = frame.bind(name, kind, binding, sensitive, shape);
                        previous.push((name, old));
                    }
                }
                if self
                    .position
                    .as_ref()
                    .is_some_and(|p| within(p.field, &inner))
                {
                    self.snapshot(frame, id, Syntax::Expression);
                }
                sensitive |= self.expr(&body[field], &inner, frame, id, true);
                for (name, old) in previous.into_iter().rev() {
                    if let Some(binding) = old {
                        frame.inputs.insert(name.into(), binding);
                    } else {
                        frame.inputs.remove(name);
                    }
                }
            }
            "object" => {
                if let Some(entries) = body.as_object() {
                    for (name, value) in entries {
                        sensitive |= kernel::sensitive_name(name);
                        let field = format!("{base}.{}", field_path::key(name));
                        sensitive |= self.expr(value, &field, frame, id, conditional);
                    }
                }
            }
            "get" => {
                sensitive |= self.expr(
                    &body["value"],
                    &format!("{base}.value"),
                    frame,
                    id,
                    conditional,
                );
                sensitive |= self.expr(
                    &body["default"],
                    &format!("{base}.default"),
                    frame,
                    id,
                    true,
                );
            }
            "not" | "string" => sensitive |= self.expr(body, &base, frame, id, conditional),
            "coalesce" | "concat" | "array" | "merge" | "and" | "or" | "eq" | "ne" | "gt"
            | "gte" | "lt" | "lte" | "in" => {
                for (i, value) in array(body).iter().enumerate() {
                    let lazy = i > 0 && matches!(tag.as_str(), "coalesce" | "and" | "or");
                    sensitive |= self.expr(
                        value,
                        &format!("{base}[{i}]"),
                        frame,
                        id,
                        conditional || lazy,
                    );
                }
            }
            _ => {}
        }
        sensitive
    }
}
