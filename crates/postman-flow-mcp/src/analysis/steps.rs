use super::*;
use kernel::authoring::StepFacts;

impl View<'_> {
    pub(super) fn steps(
        &mut self,
        group: &Value,
        base: &str,
        frame: &mut Frame,
        loops: &mut Vec<String>,
    ) {
        for (index, step) in array(group).iter().enumerate() {
            let path = format!("{base}[{index}]");
            let id = step["id"].as_str().unwrap();
            self.capture(&path, frame, Some(id));
            let Some(facts) = self.info.steps.get(id) else {
                continue;
            };
            let conditional = facts.guarded || !loops.is_empty();
            let outputs = self.outputs(step, facts, &path, id, conditional);
            if self.report.graph.valid && self.position.is_none() {
                self.describe(step, facts, &path, loops, &outputs);
            }
            if facts.guarded {
                self.expr(
                    &step["when"],
                    &format!("{path}.when"),
                    frame,
                    Some(id),
                    !loops.is_empty(),
                );
            }
            if step["steps"].is_array() {
                let mut child = frame.clone();
                self.expr(
                    &step["items"],
                    &format!("{path}.items"),
                    frame,
                    Some(id),
                    conditional,
                );
                for (key, kind, shape) in [
                    ("as", "loop_item", "unknown"),
                    ("index_as", "loop_index", "integer"),
                ] {
                    if let Some(name) = step[key].as_str() {
                        child.bind(
                            name,
                            kind,
                            self.site(&format!("{path}.{key}"), Some(id)),
                            facts.sensitive,
                            shape,
                        );
                    }
                }
                for (i, carry) in array(&step["carry"]).iter().enumerate() {
                    let at = format!("{path}.carry[{i}]");
                    self.expr(
                        &carry["initial"],
                        &format!("{at}.initial"),
                        frame,
                        Some(id),
                        conditional,
                    );
                    let sensitive = facts.sensitive
                        || output_key(&carry["from"]).is_some_and(|(step, name)| {
                            self.info
                                .steps
                                .get(step)
                                .and_then(|s| s.writes.get(name))
                                .copied()
                                .unwrap_or(true)
                        });
                    child.bind(
                        carry["name"].as_str().unwrap(),
                        "carry",
                        self.site(&at, Some(id)),
                        sensitive,
                        "unknown",
                    );
                }
                loops.push(id.into());
                self.steps(&step["steps"], &format!("{path}.steps"), &mut child, loops);
                loops.pop();
                for field in ["until", "fail_when"] {
                    self.expr(
                        &step[field],
                        &format!("{path}.{field}"),
                        &mut child,
                        Some(id),
                        true,
                    );
                }
                // These two slots cannot read outer outputs, even though
                // the loop conditions above can.
                child
                    .outputs
                    .retain(|key, _| !frame.outputs.contains_key(key));
                for (key, field) in [("exports", "collect"), ("carry", "from")] {
                    for (i, entry) in array(&step[key]).iter().enumerate() {
                        if let Some((producer, output)) = output_key(&entry[field]) {
                            self.dependency(
                                child.outputs.get(&(producer.into(), output.into())),
                                Syntax::BodyOutput,
                                &format!("{path}.{key}[{i}].{field}"),
                                Some(id),
                                true,
                            );
                        }
                    }
                }
            } else {
                self.reads(step, facts, frame, &path, id, conditional);
            }
            // Only declared contract writes cross a step boundary. The child
            // frame (including repeat carry) is gone before the next sibling.
            frame.outputs.extend(outputs);
        }
        self.capture(
            &format!("{base}[{}]", array(group).len()),
            frame,
            loops.last().map(String::as_str),
        );
    }

    fn describe(
        &mut self,
        step: &Value,
        facts: &StepFacts,
        path: &str,
        loops: &[String],
        outputs: &Outputs,
    ) {
        let id = step["id"].as_str().unwrap();
        let conditional = facts.guarded || !loops.is_empty();
        let request = if self.legacy { &step["request"] } else { step };
        let api = request["api"].as_str();
        let kind = if api.is_some() {
            "api"
        } else {
            step["kind"].as_str().unwrap_or("http")
        };
        if self.focus.is_some_and(|target| target != id) {
            return;
        }
        if self.report.graph.steps.len() >= MAX_STEPS || !self.safe_name(id) {
            self.report.graph.truncated = true;
            return;
        }
        let method = api.map_or(&request["method"], |k| {
            &self.tree["apis"][k]["request"]["method"]
        });
        let possible_write = match kind {
            "http" | "api" => !matches!(
                method
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_uppercase()
                    .as_str(),
                "GET" | "HEAD" | "OPTIONS" | "TRACE"
            ),
            "sql" | "sql_transaction" => step["mode"] == "write" || step["action"] == "commit",
            _ => false,
        };
        let count = outputs.len().min(MAX_NAMES - self.report.output_count);
        self.report.output_count += count;
        self.report.graph.truncated |= count < outputs.len() || count < facts.writes.len();
        let label = |v: &Value| v.as_str().filter(|s| self.safe_name(s)).map(str::to_owned);
        let site = |key: &str| self.site(&format!("{path}.{key}"), Some(id));
        self.report.graph.steps.push(ExplainedStep {
            id: id.into(),
            kind: kind.into(),
            origin: self.site(path, Some(id)),
            conditional,
            possible_write,
            guard: facts.guarded.then(|| site("when")),
            enclosing_loops: loops
                .iter()
                .filter(|s| self.safe_name(s))
                .cloned()
                .collect(),
            max_iterations: step["max_iterations"].as_u64(),
            until: step.get("until").map(|_| site("until")),
            fail_when: step.get("fail_when").map(|_| site("fail_when")),
            api: api.filter(|s| self.safe_name(s)).map(str::to_owned),
            profile: label(&step["datasource"]),
            transaction: label(&step["transaction"]),
            action: label(&step["action"]),
            dry_run: step["dry_run"].as_bool(),
            outputs: outputs
                .values()
                .take(count)
                .map(|c| (**c).clone())
                .collect(),
        });
    }

    fn outputs(
        &self,
        step: &Value,
        facts: &StepFacts,
        path: &str,
        id: &str,
        conditional: bool,
    ) -> Outputs {
        let kind = step["kind"].as_str().unwrap_or("http");
        let mut result = BTreeMap::new();
        if !self.safe_name(id) {
            return result;
        }
        let exports = &step["exports"];
        let indices: BTreeMap<_, _> = array(exports)
            .iter()
            .enumerate()
            .filter_map(|(i, v)| Some((v["name"].as_str()?, i)))
            .collect();
        for (name, sensitive) in &facts.writes {
            if !self.safe_name(name) {
                continue;
            }
            let (field, source, value_type) = if let Some(i) = indices.get(name.as_str()) {
                let field = format!("{path}.exports[{i}]");
                if kind == "for_each" {
                    (field, "collect", "array")
                } else {
                    (field, "export", "unknown")
                }
            } else if let Some(export) = exports.get(name) {
                (
                    format!("{path}.exports.{}", field_path::key(name)),
                    "export",
                    sql_type(export["projection"]["kind"].as_str().unwrap_or_default()),
                )
            } else if kind == "sql" {
                (path.to_owned(), "sql_builtin", sql_type(name))
            } else {
                (
                    path.to_owned(),
                    "iteration_outcome",
                    match name.as_str() {
                        "failures" => "array",
                        "has_failure" => "boolean",
                        "failure_count" => "integer",
                        _ => "string|null",
                    },
                )
            };
            let reference = if self.legacy {
                json!({"output":{"step":id, "name":name}})
            } else {
                json!({"step":id, "output":name})
            };
            result.insert(
                (id.into(), name.clone()),
                Rc::new(Candidate {
                    name: format!("{id}.{name}"),
                    kind: source,
                    origin: self.site(&field, Some(id)),
                    reference,
                    value_type,
                    sensitive: *sensitive,
                    conditional,
                }),
            );
        }
        result
    }

    fn reads(
        &mut self,
        step: &Value,
        facts: &StepFacts,
        frame: &mut Frame,
        path: &str,
        id: &str,
        conditional: bool,
    ) {
        let (request, base) = if self.legacy {
            (&step["request"], format!("{path}.request"))
        } else {
            (step, path.to_owned())
        };
        if let Some(api) = request["api"].as_str() {
            if let Some(bindings) = request["bindings"].as_object() {
                for (key, expr) in bindings {
                    if self.expr(
                        expr,
                        &format!("{base}.bindings.{}", field_path::key(key)),
                        frame,
                        Some(id),
                        conditional,
                    ) {
                        self.sensitive_params.insert((api.into(), key.clone()));
                    }
                }
            }
            if self.position.is_none() {
                self.api(api, Some(id), conditional);
            }
        } else if request.get("url").is_some() {
            self.request(request, &base, frame, Some(id), conditional);
        }
        for (i, check) in array(&step["checks"]).iter().enumerate() {
            self.expr(
                &check["equals"],
                &format!("{path}.checks[{i}].equals"),
                frame,
                Some(id),
                conditional,
            );
        }
        // Use the same parameter ordering and source translation as diagnostics.
        for field in &facts.reads {
            let expr = if let Some(key) = field.strip_prefix("params.") {
                &step["params"][key]
            } else if let Some(i) = index(field, "params[", "]") {
                &step["params"][i]
            } else if let Some(i) = index(field, "assertions[", "].expected") {
                &step["assertions"][i]["expected"]
            } else {
                continue;
            };
            self.expr(
                expr,
                &format!("{path}.{field}"),
                frame,
                Some(id),
                conditional,
            );
        }
    }

    pub(super) fn api(&mut self, api: &str, step: Option<&str>, conditional: bool) {
        let definition = &self.tree["apis"][api];
        let path = format!("apis.{}", field_path::key(api));
        let mut locals = self.builtins();
        for (i, param) in array(&definition["parameters"]).iter().enumerate() {
            let site = self.site(&format!("{path}.parameters[{i}]"), None);
            let param = param.as_str().unwrap();
            let sensitive = self.sensitive_params.contains(&(api.into(), param.into()));
            locals.bind(param, "api_parameter", site, sensitive, "unknown");
        }
        if step.is_none() {
            self.snapshot(&locals, None, Syntax::Expression);
        }
        self.request(
            &definition["request"],
            &format!("{path}.request"),
            &mut locals,
            step,
            conditional,
        );
    }

    fn request(
        &mut self,
        request: &Value,
        path: &str,
        frame: &mut Frame,
        id: Option<&str>,
        conditional: bool,
    ) {
        for (field, expr) in [
            ("url", &request["url"]),
            ("body.value", &request["body"]["value"]),
            ("auth.secret", &request["auth"]["secret"]),
        ] {
            self.expr(expr, &format!("{path}.{field}"), frame, id, conditional);
        }
        for (index, header) in array(&request["headers"]).iter().enumerate() {
            for key in ["name", "value"] {
                self.expr(
                    &header[key],
                    &format!("{path}.headers[{index}].{key}"),
                    frame,
                    id,
                    conditional,
                );
            }
        }
    }
}

fn index(field: &str, start: &str, end: &str) -> Option<usize> {
    field.strip_prefix(start)?.strip_suffix(end)?.parse().ok()
}

fn sql_type(projection: &str) -> &'static str {
    match projection {
        "rows" | "column" => "array",
        "row" | "first_row" => "object|null",
        "row_count" | "affected_rows" => "integer",
        _ => "unknown",
    }
}

pub(super) fn output_key(v: &Value) -> Option<(&str, &str)> {
    Some((
        v["step"].as_str()?,
        v["name"].as_str().or_else(|| v["output"].as_str())?,
    ))
}
