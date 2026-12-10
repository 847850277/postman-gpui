//! Headless suite compilation and reporting for plain HTTP and versioned flow files.
//!
//! Plain HTTP requests use the v1 facade. YAML documents use the shared
//! [versioned compiler and runtime](postman_flow::multi).

mod flow_runner;
mod http_file;
mod report;
mod runner;

pub use flow_runner::{
    check_flow, prepare_flow, prepare_flow_in_workspace, read_source_in_workspace,
    run_compiled_flow, run_flow, run_flow_plan, run_flow_with_progress, FlowCheckReport,
};
pub use http_file::{
    parse_http_file, Assertion, Capture, ExpectedError, HttpFile, HttpFileRequest, ParseError,
    RequestOptionOverrides,
};
pub use report::{
    AssertionReport, IterationReport, LoopIteration, LoopProgress, LoopReport, RequestReport,
    RunReport, StepStatus, StepSummary,
};
pub use runner::{compile_http_file, prepare_http_file, HeadlessRunner};
