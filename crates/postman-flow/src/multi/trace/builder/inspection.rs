use super::*;
use common_flow::{sensitive_name, FlowValue, FlowValueKind};

impl ExecutionTraceBuilder<'_> {
    fn kernel_output_type(
        &self,
        name: &str,
        value: &FlowValue,
        run: Option<&MultiRun<'_>>,
    ) -> Option<&'static str> {
        let limits = self.options.limits;
        if value.is_sensitive() || name.len() > limits.max_string_bytes || sensitive_name(name) {
            return Some("redacted");
        }
        // Never materialize an unbounded JSON representation, even temporarily.
        // Collections (including rows), bytes and tagged values stay opaque.
        let kind = match value.value() {
            FlowValueKind::Bool(_) => "boolean",
            FlowValueKind::Null => "null",
            FlowValueKind::Int(_) => "integer",
            FlowValueKind::String(s) if s.len() <= limits.max_preview_bytes => "string",
            _ => return None,
        };
        // The live v2 HttpInspector also checks configured datasource secrets.
        // Without it only the fixed redaction marker is available.
        #[cfg(feature = "http")]
        if run.is_some_and(|run| !run.is_sensitive_output(name, &value.inspection())) {
            return Some(kind);
        }
        #[cfg(not(feature = "http"))]
        let _ = (run, kind);
        Some("redacted")
    }

    pub(super) fn kernel_output(
        &mut self,
        name: &str,
        value: &FlowValue,
        run: Option<&MultiRun<'_>>,
    ) -> Option<SpanId> {
        let id = self.active().span;
        let mut attrs = None;
        if id.is_some()
            && !self.active().suppress_previews
            && self.options.inspection == TraceInspection::OutputTypes
        {
            if let Some(kind) = self
                .kernel_output_type(name, value, run)
                .filter(|s| s.len() <= self.options.limits.max_preview_bytes)
            {
                attrs = Some(Attribute::OutputPreview(kind));
            } else {
                self.recorder.trace.summary.omitted.truncated_previews += 1;
            }
        }
        self.recorder
            .event(id, "flow.output.exported", attrs.as_slice());
        id
    }
}

#[cfg(feature = "http")]
impl ExecutionTrace {
    /// Remove previously public domain measurements that now match a credential.
    /// Structural ordinals and correlation IDs are independent of these values.
    /// Called automatically when the builder observes the terminal run item.
    pub fn reclassify(&mut self, run: &MultiRun<'_>) {
        for span in &mut self.spans {
            span.reclassify(run);
        }
    }
}

#[cfg(feature = "http")]
impl TraceSpan {
    pub(super) fn reclassify(&mut self, run: &MultiRun<'_>) {
        let public = |n: u64| !run.is_sensitive_output("", &n.into());
        let keep = |a: &Attribute| match *a {
            Attribute::HttpStatus(n) => public(u64::from(n)),
            Attribute::HttpElapsedMs(n)
            | Attribute::SqlParameterCount(n)
            | Attribute::SqlRowCount(n)
            | Attribute::SqlAffectedRows(n)
            | Attribute::SqlColumnCount(n) => public(n),
            _ => true,
        };
        self.attributes.retain(keep);
        for event in &mut self.events {
            event.attributes.retain(keep);
        }
    }
}
