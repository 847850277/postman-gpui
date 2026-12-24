use std::{env, path::PathBuf, process::ExitCode};

use postman_flow_mcp::{parse_domains, FlowMcpConfig, FlowMcpServer};
use rmcp::{transport::stdio, ServiceExt};

const USAGE: &str = "Usage: postman-flow-mcp [--root DIRECTORY] [--max-steps N] [--domains http,sql|http|sql|none] [--datasources FILE]... [--allow-source-read] [--enable-run --policy FILE]";

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

async fn run() -> Result<(), String> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.iter().any(|s| matches!(s.as_str(), "--help" | "-h")) {
        println!("{USAGE}");
        return Ok(());
    }
    let config = parse_arguments(args)?;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"))
                // Legacy HTTP tracing is for local debugging. It can log step
                // labels before the run has discovered all their sensitivities.
                .add_directive("postman_flow::runtime=off".parse().unwrap()),
        )
        .with_writer(std::io::stderr)
        .try_init();

    let server = FlowMcpServer::with_config(config)?;
    let service = server
        .serve(stdio())
        .await
        .map_err(|error| format!("cannot start MCP stdio server: {error}"))?;
    service
        .waiting()
        .await
        .map_err(|error| format!("MCP server stopped with an error: {error}"))?;
    Ok(())
}

fn parse_arguments(arguments: impl IntoIterator<Item = String>) -> Result<FlowMcpConfig, String> {
    let mut args = arguments.into_iter();
    let mut config = FlowMcpConfig::default();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .filter(|s| !s.starts_with("--") && !s.is_empty())
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match flag.as_str() {
            "--root" => config.root = PathBuf::from(value()?),
            "--domains" => config.domains = parse_domains(value()?.split(','))?,
            "--datasources" => config.datasources.push(value()?.into()),
            "--allow-source-read" => config.allow_source_read = true,
            "--enable-run" => config.enable_run = true,
            "--policy" => config.policy = Some(value()?.into()),
            "--max-steps" => {
                config.max_steps = value()?
                    .parse()
                    .map_err(|_| "--max-steps requires a positive integer")?;
                if config.max_steps == 0 {
                    return Err("--max-steps must be greater than zero".into());
                }
            }
            _ => return Err(format!("unknown argument\n{USAGE}")),
        }
    }
    if config.enable_run != config.policy.is_some() {
        return Err("--enable-run and --policy FILE must be supplied together".into());
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use postman_flow::DomainSet;
    #[test]
    fn parses_scopes_flags_and_requires_both_execution_options() {
        let parse = |args: &[&str]| parse_arguments(args.iter().map(|s| s.to_string()));
        let config = parse(&[
            "--root",
            "flows",
            "--max-steps",
            "7",
            "--domains",
            "sql",
            "--datasources",
            "a",
            "--datasources",
            "b",
            "--enable-run",
            "--policy",
            "host.yml",
        ])
        .unwrap();
        assert_eq!(config.root, PathBuf::from("flows"));
        assert_eq!(config.domains, DomainSet::SQL);
        assert_eq!(config.datasources.len(), 2);
        assert_eq!(config.max_steps, 7);
        for args in [
            &["--enable-run"][..],
            &["--policy", "policy"],
            &["--max-steps", "0"],
            &["--domains", "http,none"],
            &["--root"],
            &["--domains", "other"],
        ] {
            assert!(parse(args).is_err());
        }
    }
}
