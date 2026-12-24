//! Headless suite compilation and reporting for plain HTTP and versioned flow files.
//!
//! Plain HTTP requests use the v1 facade. YAML documents use the shared
//! [versioned compiler and runtime](postman_flow::multi).

use std::path::Path;

mod flow_runner;
mod http_file;
mod report;
mod runner;

pub use flow_runner::{
    check_flow, compile_flow, prepare_flow, run_compiled_flow, run_flow, run_flow_plan,
    run_flow_with_progress, start_compiled_flow, FlowCheckReport,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileKind {
    Http,
    Flow,
}

/// Every file name suffix `postman-g` accepts, with the kind of file it names. Path errors list
/// them from here, so the messages cannot drift from what `classify_file` accepts.
const SUPPORTED_SUFFIXES: [(&str, FileKind); 5] = [
    (".http", FileKind::Http),
    (".http.yml", FileKind::Flow),
    (".http.yaml", FileKind::Flow),
    (".flow.yml", FileKind::Flow),
    (".flow.yaml", FileKind::Flow),
];

/// The supported suffixes as prose: `.http, .http.yml, … or .flow.yaml`.
pub fn supported_suffix_list() -> String {
    let suffixes = SUPPORTED_SUFFIXES.map(|(suffix, _)| suffix);
    let (last, rest) = suffixes
        .split_last()
        .expect("at least one suffix is supported");
    format!("{} or {last}", rest.join(", "))
}

pub fn classify_file(path: &Path) -> Option<FileKind> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    SUPPORTED_SUFFIXES
        .iter()
        .find(|(suffix, _)| name.ends_with(suffix))
        .map(|(_, kind)| *kind)
}
