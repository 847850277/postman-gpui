use super::{results, Status};
use postman_flow::FlowEvent;
use std::time::Instant;

pub(super) enum Message {
    Cancelling,
    Classification {
        id: String,
        kind: postman_flow::kernel::StepClassificationKind,
        value: postman_flow::InspectionValue,
    },
    Event(FlowEvent, Instant),
    Tick,
    Finished(Status),
    Outputs(Vec<results::NamedValue>, usize),
    Diagnostic {
        step: Option<String>,
        code: String,
        value: postman_flow::InspectionValue,
    },
}
