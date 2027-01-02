//! HTTPBingo-only dynamic chain: every identifier comes from a separate /uuid response.
//! /anything verifies data propagation, not order creation, payment, or settlement business rules.

#[path = "support/run.rs"]
mod runner;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let plan = runner::compile_http(include_str!("flows/httpbingo_dynamic_chain.http.yml"))?;
    runner::run_live(plan, Default::default()).await
}
