//! Execute the authoritative v1 mock/codec/schema suites through the HTTP adapter.
//! The two socket/RequestClient tests live in postman-flow/tests/transport.rs.
// Each authoritative integration suite owns its test support module.
#![allow(clippy::duplicate_mod)]
extern crate http_flow as postman_flow;
#[path = "../../postman-flow/tests/advanced_features.rs"]
mod advanced_features;
#[path = "../../postman-flow/tests/branching.rs"]
mod branching;
#[path = "../../postman-flow/tests/compiler_runtime.rs"]
mod compiler_runtime;
#[path = "../../postman-flow/tests/field_expressions.rs"]
mod field_expressions;
#[path = "../../postman-flow/tests/http_inspection.rs"]
mod http_inspection;
#[path = "../../postman-flow/tests/inspection.rs"]
mod inspection;
#[path = "../../postman-flow/tests/json_schema.rs"]
mod json_schema;
#[path = "../../postman-flow/tests/loops.rs"]
mod loops;
#[path = "../../postman-flow/tests/step_wire_validation.rs"]
mod step_wire_validation;
#[path = "../../postman-flow/tests/yaml_document.rs"]
mod yaml_document;
