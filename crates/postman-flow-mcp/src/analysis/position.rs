use super::*;

pub(super) struct Position<'a> {
    pub field: &'a str,
    pub slot: Option<String>,
    pub api: Option<String>,
    /// Set by insertion-point recognition or by visiting a real DSL expression.
    pub matched: bool,
    // collect and carry.from accept only immediate loop-body outputs.
    body_only: bool,
}

pub(super) fn within(field: &str, parent: &str) -> bool {
    field
        .strip_prefix(parent)
        .is_some_and(|s| s.is_empty() || s.starts_with(['.', '[']))
}

impl<'a> Position<'a> {
    pub fn find(tree: &Value, source: &MergedDocument, field: &'a str) -> Result<Self, String> {
        let invalid = "expected an expanded field or step insertion position such as flow.steps[0] or flow.outputs";
        if field.is_empty() || field.chars().any(char::is_control) {
            return Err(invalid.into());
        }
        let mut position = Self {
            field,
            slot: None,
            api: None,
            matched: false,
            body_only: false,
        };
        let exists = source.field_origin(field).is_some();
        if within(field, "flow.outputs")
            && (exists
                || field == "flow.outputs"
                || field == format!("flow.outputs[{}]", array(&tree["flow"]["outputs"]).len()))
        {
            position.slot = Some("flow.outputs".into());
            position.matched = field == "flow.outputs"
                || field == format!("flow.outputs[{}]", array(&tree["flow"]["outputs"]).len());
            return Ok(position);
        }
        if let Some(apis) = tree["apis"].as_object() {
            for name in apis.keys() {
                if exists && within(field, &format!("apis.{}.request", field_path::key(name))) {
                    position.api = Some(name.clone());
                    return Ok(position);
                }
            }
        }
        let mut group = &tree["flow"]["steps"];
        let mut base = "flow.steps".to_owned();
        loop {
            let steps = array(group);
            if field == base || field == format!("{base}[{}]", steps.len()) {
                position.slot = Some(format!("{base}[{}]", steps.len()));
                position.matched = true;
                return Ok(position);
            }
            let (index, rest) = field
                .strip_prefix(&base)
                .and_then(|s| s.strip_prefix('['))
                .and_then(|s| s.split_once(']'))
                .ok_or(invalid)?;
            let i = index.parse::<usize>().map_err(|_| invalid)?;
            let step = steps.get(i).ok_or(invalid)?;
            let path = format!("{base}[{i}]");
            if index != i.to_string() || (!rest.is_empty() && !rest.starts_with('.')) {
                return Err(invalid.into());
            }
            if step["steps"].is_array() && within(rest, ".steps") {
                group = &step["steps"];
                base = format!("{path}.steps");
                continue;
            }
            if !exists {
                return Err(invalid.into());
            }
            if let Some((list, member)) = rest.split_once(']') {
                position.body_only = (list.starts_with(".exports[") && member == ".collect")
                    || (list.starts_with(".carry[") && member == ".from");
            }
            position.matched = rest.is_empty() || position.body_only;
            position.slot = Some(
                if position.body_only || within(rest, ".until") || within(rest, ".fail_when") {
                    format!("{path}.steps[{}]", array(&step["steps"]).len())
                } else {
                    path
                },
            );
            return Ok(position);
        }
    }
}

impl View<'_> {
    pub(super) fn capture(&mut self, slot: &str, frame: &Frame, step: Option<&str>) {
        let Some(pos) = &self.position else { return };
        if !pos.matched || pos.slot.as_deref() != Some(slot) {
            return;
        }
        self.snapshot(frame, step, Syntax::Expression);
    }

    // Snapshot once at the actual expression, after applying lexical shadowing.
    pub(super) fn snapshot(&mut self, frame: &Frame, step: Option<&str>, syntax: Syntax) {
        let Some(pos) = &self.position else { return };
        if self.report.reserve(self.site_size(pos.field, step)) {
            self.report.position = Some(self.site(pos.field, step));
        }
        let syntax = if pos.body_only {
            Syntax::BodyOutput
        } else {
            syntax
        };
        let visible = self.info.visible.as_ref();
        let mut names = Vec::new();
        let mut push = |candidate: &Candidate| {
            if names.len() < MAX_NAMES && self.report.reserve(candidate.size(syntax)) {
                let candidate = candidate.at_use(syntax);
                if matches!(syntax, Syntax::Calc) {
                    let symbol = candidate.reference.as_str().unwrap_or_default();
                    let parsed = if self.legacy {
                        kernel::calc::Expression::parse(symbol)
                    } else {
                        kernel::calc::Expression::parse_decimal(symbol, Default::default())
                    };
                    if !parsed.is_ok_and(|calc| calc.variables().eq([candidate.name.as_str()])) {
                        self.report.graph.truncated = true;
                        return;
                    }
                }
                names.push(candidate);
            } else {
                self.report.graph.truncated = true;
            }
        };
        if !pos.body_only {
            for (name, candidate) in &frame.inputs {
                if !matches!(
                    candidate.kind,
                    "input" | "loop_item" | "loop_index" | "carry"
                ) || visible.is_some_and(|v| v.inputs.contains(name))
                {
                    push(candidate);
                }
            }
        }
        for (key, candidate) in &frame.outputs {
            if !visible.is_some_and(|v| v.outputs.contains(key)) {
                continue;
            }
            if pos.body_only
                && !pos
                    .slot
                    .as_deref()
                    .and_then(|s| s.rsplit_once('['))
                    .is_some_and(|(group, _)| within(&candidate.origin.field, group))
            {
                continue;
            }
            if matches!(syntax, Syntax::Calc)
                && (frame.inputs.contains_key(&candidate.name) || key.0.contains('.'))
            {
                continue;
            }
            push(candidate);
        }
        self.report.candidates = names;
    }
}
