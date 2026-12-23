use super::{steps::output_key, *};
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
                && !self.report.unresolved.iter().any(|s| s == path)
                && self.source.field_origin(path).is_some()
            {
                if self.report.unresolved.len() < MAX_DIAGNOSTICS
                    && self.report.reserve(budget::text(path))
                {
                    self.report.unresolved.push(path.to_owned());
                } else {
                    self.report.graph.truncated = true;
                }
            }
            return true;
        };
        if self.report.graph.valid
            && self.position.is_none()
            && self
                .focus
                .is_none_or(|s| Some(s) == id || Some(s) == producer.origin.step_id.as_deref())
        {
            if self.report.graph.dependencies.len() < MAX_EDGES
                && self
                    .report
                    .reserve(64 + producer.size(syntax) + self.site_size(path, id))
            {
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
        if let Some(position) = self
            .position
            .as_mut()
            .filter(|p| !expr.is_null() && p.field == path)
        {
            position.matched = true;
            // A whole predicate needs a condition, whereas its operands take values.
            let condition = expr.as_object().is_some_and(|fields| {
                fields.keys().any(|key| {
                    matches!(
                        key.as_str(),
                        "eq" | "ne" | "gt" | "gte" | "lt" | "lte" | "in" | "and" | "or" | "not"
                    )
                })
            });
            self.snapshot(
                frame,
                id,
                if condition {
                    Syntax::Condition
                } else {
                    Syntax::Expression
                },
            );
        }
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
                if let Some(pos) = self.position.as_mut().filter(|p| p.field == base) {
                    pos.matched = true;
                    self.snapshot(frame, id, Syntax::Calc);
                }
                let source = body.as_str().unwrap_or_default();
                let parsed = if self.legacy {
                    Expression::parse(source)
                } else {
                    Expression::parse_decimal(source, Default::default())
                };
                if let Ok(calc) = parsed {
                    // One consumer field per calc. Identical occurrences have
                    // the same producer and conditionality at this use site.
                    let mut seen = BTreeSet::new();
                    for name in calc.variables().filter(|name| seen.insert(*name)) {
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
