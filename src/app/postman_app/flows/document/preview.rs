//! Display and clipboard text must never be used for persistence or compilation.
use super::{syntax, v2_sensitive, FlowInputSpec, RawDocument, Snapshot};
use serde_json::Value;
use std::ops::Range;

const REDACTED: &str = "[REDACTED]";
const UNSAFE: &str = "Sensitive defaults cannot be safely isolated in this YAML";

impl Snapshot {
    fn redact_default(&self, input: &FlowInputSpec) -> bool {
        input.default.is_some() && (input.sensitive || (self.version() == 2 && v2_sensitive(input)))
    }

    pub fn has_sensitive_defaults(&self) -> bool {
        self.flow()
            .inputs
            .iter()
            .any(|input| self.redact_default(input))
    }

    pub fn preview_yaml(&self, step: Option<&str>) -> Result<String, String> {
        if let Self::Source { http, raw } = self {
            // Validate before resolving a step alias. Its target could itself be
            // an anchored input default outside the step sequence.
            let ranges = raw.redactions(&http.inputs)?;
            if let Some(id) = step {
                return self.step_yaml(id).ok_or_else(|| "Step unavailable".into());
            }
            let replacement = Value::String(REDACTED.into()).to_string();
            let mut source = String::with_capacity(raw.source.len());
            let mut start = 0;
            for range in ranges {
                source.push_str(&raw.source[start..range.start]);
                if range.is_empty() && source.ends_with(':') {
                    source.push(' ');
                }
                source.push_str(&replacement);
                start = range.end;
            }
            source.push_str(&raw.source[start..]);
            return Ok(source);
        }

        if !self.has_sensitive_defaults() {
            return self.yaml();
        }
        let mut preview = self.clone();
        for input in &mut preview.editable_flow().unwrap().inputs {
            if self.redact_default(input) {
                input.default = Some(Value::String(REDACTED.into()));
            }
        }
        preview.yaml()
    }
}

impl RawDocument {
    fn redactions(&self, specs: &[FlowInputSpec]) -> Result<Vec<Range<usize>>, String> {
        let flow = unique(&self.root, "flow")?.ok_or(UNSAFE)?;
        let Some(inputs) = unique(flow, "inputs")? else {
            return Ok(Vec::new());
        };
        if !inputs.is_sequence() || inputs.items().len() != specs.len() {
            return Err(UNSAFE.into());
        }
        let mut ranges = Vec::new();
        for (node, spec) in inputs.items().iter().zip(specs) {
            unique(node, "name")?;
            unique(node, "sensitive")?;
            let Some(default) = unique(node, "default")? else {
                continue;
            };
            if spec.default.is_none() {
                return Err(UNSAFE.into());
            }
            if !spec.sensitive {
                continue;
            }
            // A shared value may be defined or referenced elsewhere in the file.
            if self.root.is_shared()
                || flow.is_shared()
                || inputs.is_shared()
                || node.is_shared()
                || default.has_anchor()
            {
                return Err(UNSAFE.into());
            }
            let start = default.range.start;
            let len = self.source[default.range.clone()].trim_end().len();
            ranges.push(start..start + len);
        }
        Ok(ranges)
    }
}

// Never choose between competing declarations when deciding what to hide.
fn unique<'a>(node: &'a syntax::Node, key: &str) -> Result<Option<&'a syntax::Node>, String> {
    let syntax::Kind::Map(fields, _) = &node.resolved().kind else {
        return Err(UNSAFE.into());
    };
    let mut matches = fields.iter().filter(|(k, _)| k.text() == Some(key));
    let first = matches.next().map(|(_, value)| value);
    if matches.next().is_some() {
        return Err(UNSAFE.into());
    }
    Ok(first)
}
