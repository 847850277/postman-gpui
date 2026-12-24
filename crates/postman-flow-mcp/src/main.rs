use std::{env, process::ExitCode};

#[tokio::main]
async fn main() -> ExitCode {
    postman_flow_mcp::run_cli("postman-flow-mcp", env::args().skip(1)).await
}
