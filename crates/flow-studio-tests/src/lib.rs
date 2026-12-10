//! Compile the actual portable Flow Studio sources and worker regressions without
//! a native window-system toolchain. GPUI interaction tests remain in the app.
#![cfg(test)]
#![allow(dead_code)]
mod models {
    pub use postman_http::request::HttpMethod;
}
include!(concat!(env!("OUT_DIR"), "/sources.rs"));
