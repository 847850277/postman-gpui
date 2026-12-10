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
    parse_body_expression, parse_condition_expression, parse_flow_yaml, parse_header_expressions,
    parse_input_value, parse_text_expression, write_body_expression, write_condition_expression,
    write_flow_yaml, write_header_expressions, write_response_check, write_text_expression,
    DocumentError, DocumentErrorCode, EditorLayout, FlowDocument, NodePosition,
    FLOW_DOCUMENT_SCHEMA_JSON, FLOW_DOCUMENT_VERSION,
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
    pub use crate::json_path::{BoundedJsonPath, JsonPath};
    pub use crate::model::validate_signature_param;
    pub use crate::plan::CompiledCheck;
    pub use crate::runtime::{
        evaluate_check, evaluate_error_check, evaluate_json_check, inspect_check, sign_request,
        CheckResult,
    };
}
