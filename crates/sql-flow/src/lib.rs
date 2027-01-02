//! SQL domain adapter for the common-flow microkernel.
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

mod compiler;
mod drivers;
mod inspection;
mod model;
mod observation;
mod runtime;
mod values;

pub use model::*;
pub use observation::*;
pub use runtime::{DatasourceProfile, PoolSnapshot, SensitiveString, SqlRuntime};

/// JSON Schema fragment for downstream flow editors. No schema generator dependency.
pub fn sql_step_schema_json() -> serde_json::Value {
    model::schema()
}
