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
        self.output(|builder| builder.kernel_output_type(name, value, run))
    }

    #[cfg(feature = "http")]
    pub(super) fn legacy_output(
        &mut self,
        name: &str,
        value: &http_flow::InspectionValue,
    ) -> Option<SpanId> {
        self.output(|builder| {
            if value.is_truncated() || value.byte_len() > builder.options.limits.max_preview_bytes {
                None
            } else if !value.redacted_paths().is_empty()
                || name.len() > builder.options.limits.max_string_bytes
                || sensitive_name(name)
            {
                Some("redacted")
            } else {
                Some(value.kind())
            }
        })
    }

    fn output(&mut self, preview: impl FnOnce(&Self) -> Option<&'static str>) -> Option<SpanId> {
        let id = self.active().span;
        let mut attrs = None;
        if id.is_some() && self.options.inspection == TraceInspection::OutputTypes {
            if let Some(kind) =
                preview(self).filter(|s| s.len() <= self.options.limits.max_preview_bytes)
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
