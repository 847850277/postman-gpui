//! Live HTTPBingo example: inputs -> JSON values -> response exports -> another JSON request.
//! Strings are escaped by serialization; numeric-looking strings stay strings.

#[path = "support/run.rs"]
mod runner;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let plan = runner::compile_http(include_str!("flows/httpbingo_json_values.http.yml"))?;
    runner::run_live(plan, Default::default()).await
}
