//! HTTP domain adapter over the protocol-agnostic `common-flow` kernel.
//!
//! Owns the HTTP v1 source model and codecs, catalog compilation, request/response
//! protocol work, and the stable event/inspection projection reexported by `postman-flow`.
//! Every executable plan contains a compiled kernel plan. Expressions, conditions,
//! loops, cancellation and run resource lifetime execute in that shared kernel.
//!
//! Parse or construct a FlowDefinition, compile an immutable FlowPlan, and execute it with
//! a caller-supplied HTTP transport and session. Version 1 supports ordered HTTP steps,
//! conditions, bounded collection iteration and bounded polling; source documents and optional
//! editor layout remain separate from runtime state.
//!
//! ## Check whether a flow passed
//!
//! [`execute_flow`] returns a lazy stream. Collecting it runs the flow and can
//! succeed even when a response fails a check. Read `success` from the final
//! [`FlowEvent::FlowFinished`] event to tell whether the flow passed.
//!
//! This transport returns a fixed status without opening a network connection.
//!
//! ```
//! use futures::{executor::block_on, TryStreamExt};
//! use http_flow::{
//!     compile_flow, execute_flow, ApiCatalog, CompileEnvironment, FlowDefinition, FlowEvent,
//!     FlowSessionEnvironment, HttpRequestTemplate, HttpStepDefinition, ResponseCheck, TextTemplate,
//! };
//! use postman_http::{
//!     request::{HttpMethod, Request, RequestOptions},
//!     HttpError, HttpResponse, HttpTransport,
//! };
//!
//! struct FixedStatus(u16);
//!
//! impl HttpTransport for FixedStatus {
//!     async fn execute(&self, _: Request, _: RequestOptions) -> Result<HttpResponse, HttpError> {
//!         Ok(HttpResponse::new(self.0, vec![], String::new()))
//!     }
//! }
//!
//! fn main() {
//!     let mut flow = FlowDefinition::new("Health check");
//!     let request = HttpRequestTemplate::new(
//!         HttpMethod::GET,
//!         TextTemplate::literal("https://example.test/health"),
//!     );
//!     flow.steps.push(
//!         HttpStepDefinition::new("health", "Check service health", request)
//!             .check(ResponseCheck::StatusEquals(200)),
//!     );
//!     let plan = compile_flow(&flow, &ApiCatalog::new(), &CompileEnvironment::default()).unwrap();
//!
//!     for (status, expected) in [(200, true), (503, false)] {
//!         let stream = execute_flow(
//!             plan.clone(),
//!             FixedStatus(status),
//!             FlowSessionEnvironment::default(),
//!         )
//!         .unwrap();
//!         let events = block_on(stream.try_collect::<Vec<_>>()).unwrap();
//!         let Some(FlowEvent::FlowFinished { success, .. }) = events.last() else {
//!             panic!("expected a final FlowFinished event");
//!         };
//!         assert_eq!(*success, expected, "HTTP {status}");
//!     }
//! }
//! ```

pub mod calc;
mod catalog;
mod compiler;
mod document;
mod inspection;
mod json_path;
pub use inspection::InspectionValue;
mod lower;
mod model;
mod plan;
mod runtime;
mod schema;
pub use schema::http_step_schema_json;
mod validation;

pub use catalog::{ApiCatalog, ApiDefinition};
pub use compiler::{
    compile_flow, CompileEnvironment, Diagnostic, DiagnosticCode, DiagnosticLocation,
};
pub use document::{
    decode_http_step, encode_http_step, parse_body_expression, parse_condition_expression,
    parse_flow_yaml, parse_header_expressions, parse_input_value, parse_text_expression,
    write_body_expression, write_condition_expression, write_flow_yaml, write_header_expressions,
    write_response_check, write_text_expression, DocumentError, DocumentErrorCode, EditorLayout,
    FlowDocument, NodePosition, FLOW_DOCUMENT_SCHEMA_JSON, FLOW_DOCUMENT_VERSION,
};
pub use model::{
    ApiCall, AuthTemplate, BodyTemplate, ConditionExpr, ExpectedError, FlowDefinition, FlowEvent,
    FlowInputSpec, FlowInputs, FlowOutputSpec, FlowOutputs, FlowValue, ForEachDefinition,
    HttpRequestSource, HttpRequestTemplate, HttpStepDefinition, JsonTemplate, LoopCarry,
    LoopCollection, LoopErrorPolicy, LoopFinishReason, LoopKind, RepeatUntilDefinition,
    RequestOptionOverrides, ResponseCheck, ResponseExport, StepOutcome, TemplatePart, TextTemplate,
    ValueReference,
};
pub use plan::FlowPlan;
pub use runtime::{
    execute_flow, execute_flow_with_cancellation, is_builtin_variable, FlowError,
    FlowSessionEnvironment,
};
pub use validation::{validate_definition_name, validate_json_path, validate_response_status};

/// HTTP protocol primitives shared with typed flow hosts. Checks accept a host-resolved
/// expectation; JSONPath compilation, signing and inspection use the same v1 implementations.
pub mod protocol {
    pub use crate::inspection::HttpInspector;
    pub use crate::json_path::JsonPath;
    pub use crate::model::validate_signature_param;
    pub use crate::plan::CompiledCheck;
    pub use crate::runtime::{
        evaluate_check, evaluate_error_check, evaluate_json_check, execute_flow_with_host_secrets,
        execute_flow_with_metadata, inspect_check, sign_request, CheckResult, RunMetadata,
    };
}
