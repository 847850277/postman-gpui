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

/// Draft 2020-12 editor schema for both HTTP v1 and all-domain v2 documents.
/// The HTTP re-export `FLOW_DOCUMENT_SCHEMA_JSON` remains strictly v1; use
/// `multi_flow_schema_json` for a v2 schema restricted to enabled domains.
pub const VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON: &str = include_str!("../flow-v1.schema.json");
