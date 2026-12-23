//! Bound work implicit in API expansion and lexical scopes before lowering.
//! The estimates use saturating arithmetic, independently of response limits.
use super::{array, BTreeMap, Value};

const WORK_LIMIT: usize = 16 * 1024 * 1024;
const NODE_COST: usize = 128;

#[derive(Default)]
struct Cost {
    bytes: usize,
    nodes: usize,
    inputs: usize,
}

impl Cost {
    fn measure(value: &Value) -> Self {
        let mut result = Self::default();
        result.visit(value);
        result
    }

    fn visit(&mut self, value: &Value) {
        self.nodes += 1;
        match value {
            Value::Object(fields) => {
                self.inputs += usize::from(fields.contains_key("input"));
                for (key, child) in fields {
                    self.bytes += key.len();
                    self.visit(child);
                }
            }
            Value::Array(items) => {
                for child in items {
                    self.visit(child);
                }
            }
            Value::String(s) => self.bytes += s.len(),
            _ => {}
        }
    }

    // Source size is already bounded. Expansion products can exceed usize.
    fn weight(&self, id: &str) -> usize {
        self.bytes
            .saturating_add(self.nodes.saturating_mul(NODE_COST + id.len()))
    }
}

pub(super) fn fits(tree: &Value) -> bool {
    let mut work = Cost::measure(tree).weight("");
    let mut templates = BTreeMap::new();
    if let Some(apis) = tree["apis"].as_object() {
        for (name, api) in apis {
            // Include the API name copied into source locations, and account
            // for repeated interpolation within a single legacy template.
            let cost = Cost::measure(api);
            let reads = 3 + array(&api["request"]["headers"]).len() * 2;
            let weight = cost.weight(name);
            work = work.saturating_add(weight);
            templates.insert(name.as_str(), (weight, reads.max(cost.inputs), cost.nodes));
        }
    }
    let inputs = Cost::measure(&tree["flow"]["inputs"]).weight("");
    let mut groups = vec![&tree["flow"]["steps"]];
    while let Some(group) = groups.pop() {
        for step in array(group) {
            if step["steps"].is_array() {
                groups.push(&step["steps"]);
                work = work.saturating_add(inputs);
            }
            let request = step.get("request").unwrap_or(step);
            let id = step["id"].as_str().unwrap_or_default();
            if let Some((size, reads, nodes)) =
                request["api"].as_str().and_then(|n| templates.get(n))
            {
                let bindings = Cost::measure(&request["bindings"]).weight("");
                work = work
                    .saturating_add(*size)
                    .saturating_add(nodes.saturating_mul(id.len()))
                    .saturating_add(bindings.saturating_mul(*reads));
            }
            // Identities are copied into diagnostics, nested scopes and writes.
            let passes = 1 + array(&step["carry"]).len();
            work = work.saturating_add(Cost::measure(step).weight(id).saturating_mul(passes));
            if work > WORK_LIMIT {
                return false;
            }
        }
    }
    work <= WORK_LIMIT
}

// Account for compact structured JSON before copying source strings into the
// response. Fixed allowances cover keys, punctuation, booleans and numbers.
// The MCP transport additionally emits a text representation of this object.
const RESPONSE_LIMIT: usize = 96 * 1024;
const TEXT_LIMIT: usize = 1024;

#[derive(Default)]
pub(super) struct Response {
    used: usize,
}

impl super::Report {
    pub(super) fn reserve(&mut self, size: usize) -> bool {
        // Reserve space for the envelope including next_tool and truncated.
        if self.budget.used.saturating_add(size) > RESPONSE_LIMIT - 256 {
            self.graph.truncated = true;
            return false;
        }
        self.budget.used += size;
        true
    }
}

pub(super) fn text(s: &str) -> usize {
    if s.len() > TEXT_LIMIT {
        return RESPONSE_LIMIT;
    }
    3 + s
        .bytes()
        .map(|b| match b {
            b'"' | b'\\' => 2,
            0..=31 => 6,
            _ => 1,
        })
        .sum::<usize>()
}

pub(super) fn site(field: &str, id: Option<&str>, origin: Option<(&str, &str)>) -> usize {
    64 + text(field)
        + id.map_or(0, text)
        + origin.map_or(0, |(file, source)| text(file) + text(source))
}

impl super::View<'_> {
    pub(super) fn site_size(&self, field: &str, id: Option<&str>) -> usize {
        site(field, id, self.source.field_origin(field))
    }
}

impl super::Candidate {
    pub(super) fn size(&self, syntax: super::Syntax) -> usize {
        let at = &self.origin;
        let name = text(&self.name);
        // A reference contains either the input name or the two parts of
        // step.output. Calc adds backticks and quotes backslashes/backticks.
        let extra = if matches!(syntax, super::Syntax::Calc) {
            if self.name.len() > TEXT_LIMIT {
                return RESPONSE_LIMIT;
            }
            let escapes = self.name.matches(['\\', '`']).count();
            if self.name.len() + escapes + 2 > TEXT_LIMIT {
                return RESPONSE_LIMIT;
            }
            2 * escapes + 2
        } else {
            0
        };
        152 + text(self.kind)
            + text(self.value_type)
            + name * 2
            + extra
            + site(
                &at.field,
                at.step_id.as_deref(),
                at.file.as_deref().zip(at.source_field.as_deref()),
            )
    }
}

pub(super) fn diagnostic(d: &super::FlowDiagnostic) -> usize {
    let at = &d.location;
    176 + text(&d.code)
        + text(&d.message)
        + text(&d.hint)
        + text(&at.field)
        + [&at.file, &at.step_id, &at.api_id]
            .into_iter()
            .flatten()
            .map(|v| text(v))
            .sum::<usize>()
}
