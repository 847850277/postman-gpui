//! Shared static flow compiler, domain selection and run environment.
#![deny(unsafe_code)]

pub use common_flow as kernel;
#[cfg(feature = "http")]
pub use http_flow::*;
#[cfg(feature = "sql")]
pub use sql_flow as sql;

pub mod files;
pub mod multi;
pub use multi::{multi_flow_schema_json, DomainSet};

/// Draft 2020-12 editor schema for Flow v2 with all domains enabled.
/// Use [multi_flow_schema_json] to restrict it to the host's domains.
pub const FLOW_DOCUMENT_SCHEMA_JSON: &str = include_str!("../flow.schema.json");
