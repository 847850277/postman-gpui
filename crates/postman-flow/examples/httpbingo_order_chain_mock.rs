#[path = "support/run.rs"]
mod runner;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let plan = runner::compile_http(include_str!("flows/httpbingo_order_chain.http.yml"))?;
    runner::run_live(plan, Default::default()).await
}
