//! Domain-independent flow microkernel. See the crate README for adapter and lifecycle contracts.
//! Only [`compile_flow`] creates an executable [`FlowPlan`]. No I/O runs during compilation.
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

pub mod calc;
mod compiler;
mod expression;
mod inspection;
mod interface;
mod legacy_json;
mod model;
mod outcome;
mod plan;
mod resources;
mod runtime;
mod value;

pub use compiler::*;
pub use expression::*;
pub use inspection::sensitive_name;
pub use interface::*;
pub use model::*;
pub use outcome::*;
pub use plan::FlowPlan;
pub use resources::*;
pub use runtime::*;
pub use value::*;

#[cfg(test)]
mod tests;
