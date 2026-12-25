use std::{path::PathBuf, process::ExitCode};

use crate::{parse_domains, FlowMcpConfig, FlowMcpServer};
use rmcp::{transport::stdio, ServiceExt};

fn usage(command: &str) -> String {
    format!("Usage: {command} [--root DIRECTORY] [--max-steps N] [--domains http,sql|http|sql|none] [--datasources FILE]... [--policy FILE] [--disable-run]
HTTP runs by default. Supply SQL connections with --datasources. Use --disable-run for authoring only.
--enable-run is accepted for compatibility. Use -h or --help to show this help.")
}

/// Run the stdio server on the caller's Tokio runtime. Pass only the flags after
/// `command`, which is the invocation shown in help and usage errors.
pub async fn run_cli(command: &str, args: impl Iterator<Item = String>) -> ExitCode {
    match run(command, args.collect()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

/// Install the same stderr logging policy for the CLI and both MCP entry points.
/// The parser logs SQL tokens, the driver logs prepared statements and rmcp
/// logs complete tool arguments at debug level. Keep these out of the host's
/// logs even when RUST_LOG selects a more specific module.
pub fn init_cli_tracing(filter: tracing_subscriber::EnvFilter) {
    use tracing_subscriber::{filter::filter_fn, prelude::*};

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(filter_fn(|meta| {
            let target = meta.target().split("::").next().unwrap_or_default();
            !matches!(target, "sqlparser" | "tokio_postgres")
                && (target != "rmcp" || *meta.level() <= tracing::Level::WARN)
        }))
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .try_init();
}

async fn run(command: &str, args: Vec<String>) -> Result<(), String> {
    if args.iter().any(|s| matches!(s.as_str(), "--help" | "-h")) {
        println!("{}", usage(command));
        return Ok(());
    }
    let config = parse_arguments(command, args)?;
    init_cli_tracing(
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
    );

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

fn parse_arguments(
    command: &str,
    arguments: impl IntoIterator<Item = String>,
) -> Result<FlowMcpConfig, String> {
    let mut args = arguments.into_iter();
    let mut config = FlowMcpConfig::default();
    let mut explicit_run = None;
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
            // Keep accepting the original opt-in flag in existing client configurations.
            "--enable-run" | "--disable-run" => {
                let enabled = flag == "--enable-run";
                if explicit_run
                    .replace(enabled)
                    .is_some_and(|old| old != enabled)
                {
                    return Err("--enable-run and --disable-run conflict".into());
                }
                config.enable_run = enabled;
            }
            "--policy" => config.policy = Some(value()?.into()),
            "--max-steps" => {
                config.max_steps = value()?
                    .parse()
                    .map_err(|_| "--max-steps requires a positive integer")?;
                if config.max_steps == 0 {
                    return Err("--max-steps must be greater than zero".into());
                }
            }
            _ => return Err(format!("unknown argument\n{}", usage(command))),
        }
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use postman_flow::DomainSet;
    #[test]
    fn execution_defaults_on_and_policy_is_optional() {
        let parse =
            |args: &[&str]| parse_arguments("postman-flow-mcp", args.iter().map(|s| s.to_string()));
        assert!(parse(&[]).unwrap().enable_run);
        assert!(parse(&["--policy", "policy"]).unwrap().enable_run);
        assert!(!parse(&["--disable-run"]).unwrap().enable_run);
        assert!(
            !parse(&["--policy", "policy", "--disable-run"])
                .unwrap()
                .enable_run
        );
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
        assert!(config.enable_run);
        for args in [
            &["--enable-run", "--disable-run"][..],
            &["--disable-run", "--enable-run"],
            &["--policy"],
            &["--max-steps", "0"],
            &["--domains", "http,none"],
            &["--root"],
            &["--domains", "other"],
        ] {
            assert!(parse(args).is_err());
        }
    }
}
