//! Domain-independent flow microkernel. See the crate README for adapter and lifecycle contracts.
//! Only [`compile_flow`] creates an executable [`FlowPlan`]. No I/O runs during compilation.
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod authoring;
pub mod calc;
mod compiler;
mod expression;
pub mod field_path;
mod inspection;
mod legacy_json;
mod model;
pub mod named;
mod plan;
mod resources;
mod runtime;
mod value;

pub use compiler::*;
pub use expression::*;
pub use inspection::sensitive_name;
pub use model::*;
pub use plan::FlowPlan;
pub use resources::*;
pub use runtime::*;
pub use value::*;

#[cfg(test)]
mod tests;
