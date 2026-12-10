//! Shared static flow compiler, domain selection and run environment.
//! The original HTTP v1 API remains available at the crate root.
#![deny(unsafe_code)]

pub use common_flow as kernel;
#[cfg(feature = "http")]
pub use http_flow::*;
#[cfg(feature = "sql")]
pub use sql_flow as sql;

pub mod files;
pub mod multi;
pub use multi::{multi_flow_schema_json, DomainSet};
