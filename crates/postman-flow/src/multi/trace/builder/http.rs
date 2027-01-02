use super::*;
use http_flow::HttpEvent as H;

impl ExecutionTraceBuilder<'_> {
    pub(super) fn http(&mut self, event: &H) -> Projection {
        let frame = self.active();
        let id = frame.span;
        let span = match event {
            H::RequestPrepared {
                step_id,
                inspection,
            } => {
                if frame.step != Some(step_id) {
                    return Projection::NoChange;
                }
                // Read only the sanitized method field. Neither the inspection
                // object nor any of its strings are retained.
                let Some(method) = inspection.value().and_then(|v| v.get("method")?.as_str())
                else {
                    return Projection::NoChange;
                };
                let method = match method {
                    "GET" => "GET",
                    "PUT" => "PUT",
                    "POST" => "POST",
                    "PATCH" => "PATCH",
                    "DELETE" => "DELETE",
                    "OPTIONS" => "OPTIONS",
                    "HEAD" => "HEAD",
                    _ => return Projection::NoChange,
                };
                self.recorder.attribute(id, Attribute::HttpMethod(method));
                id
            }
            H::ResponseReceived {
                step_id,
                inspection,
                ..
            } => {
                if frame.step != Some(step_id) {
                    return Projection::NoChange;
                }
                // Credentials can match numeric scalars. Read each field only
                // from the inspected projection, even for local reveal runs.
                let Some(safe) = inspection.value() else {
                    return Projection::NoChange;
                };
                let status = safe["status"].as_u64().and_then(|n| u16::try_from(n).ok());
                let elapsed = safe["elapsed_ms"].as_u64();
                if status.is_none() && elapsed.is_none() {
                    return Projection::NoChange;
                }
                if let Some(status) = status {
                    self.recorder.attribute(id, Attribute::HttpStatus(status));
                }
                if let Some(ms) = elapsed {
                    self.recorder.attribute(id, Attribute::HttpElapsedMs(ms));
                }
                id
            }
            H::CheckFinished {
                step_id, success, ..
            } => {
                if frame.step != Some(step_id) {
                    return Projection::NoChange;
                }
                // The executor emits checks in declaration order.
                self.frames[self.depth].checks += 1;
                self.recorder.event(
                    id,
                    "flow.http.check",
                    &[
                        Attribute::CheckIndex(frame.checks),
                        Attribute::CheckSuccess(*success),
                    ],
                );
                id
            }
        };
        Projection::for_span(span)
    }
}
