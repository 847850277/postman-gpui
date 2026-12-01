//! Backwards-compatible HTTP v1 facade over `http-flow` and the `common-flow` kernel.
//!
//! Existing CLI, MCP and GPUI clients keep one DSL surface. Compilation, HTTP
//! execution and document codecs are implemented by `http-flow`; orchestration
//! and expression evaluation run in `common-flow`. F4 (#271) will extend this
//! facade into the shared multi-domain aggregation surface.

pub use http_flow::*;
