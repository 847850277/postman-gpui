use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use postman_cli::{
    parse_http_file, prepare_flow_in_workspace, prepare_http_file, read_source_in_workspace,
    run_compiled_flow, run_flow_plan, RunReport, StepStatus,
};
use postman_flow::{
    multi::{CompileOptions, CompiledFlow, DatasourceConfig, MultiSession, StepKind},
    FlowInputs, FlowPlan,
};
use postman_http::request::{RedirectPolicy, RequestOptions};
use postman_request::LazyRequestClient;
use serde::Serialize;

const USAGE: &str = "Usage: postman-g check <file-or-directory>... [--root DIRECTORY] [--datasources FILE]... [--datasource name={profile}]... [--json]\n       postman-g run <file-or-directory>... [--check] [--root DIRECTORY] [--datasources FILE]... [--datasource name={profile}]... [--var name=value]... [--input name=value]... [--timeout-ms N] [--no-follow-redirects] [--json] [--strict] [-v|--verbose]";

struct RunArguments {
    paths: Vec<PathBuf>,
    root: Option<PathBuf>,
    configs: Vec<PathBuf>,
    profiles: Vec<String>,
    variables: BTreeMap<String, String>,
    timeout_ms: Option<u64>,
    follow_redirects: bool,
    json: bool,
    check: bool,
    verbose: bool,
    strict: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FileKind {
    Http,
    Flow,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DiscoveredFile {
    path: PathBuf,
    kind: FileKind,
}

#[derive(Serialize)]
struct SuiteReport<R = RunReport> {
    schema_version: u8,
    success: bool,
    files: Vec<FileReport<R>>,
}

#[derive(Serialize)]
struct FileReport<R = RunReport> {
    path: String,
    report: R,
}

#[tokio::main]
async fn main() -> ExitCode {
    match execute(env::args().skip(1).collect()).await {
        Ok(success) if success => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(1),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}

async fn execute(arguments: Vec<String>) -> Result<bool, String> {
    if arguments
        .iter()
        .any(|argument| matches!(argument.as_str(), "-h" | "--help"))
    {
        println!("{USAGE}");
        return Ok(true);
    }

    let arguments = parse_arguments(arguments)?;
    if arguments.verbose {
        let env_filter =
            tracing_subscriber::EnvFilter::new("postman_flow=debug,postman_cli=debug,info");
        let _ = tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_writer(std::io::stderr)
            .try_init();
    } else if env::var_os("RUST_LOG").is_some() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_writer(std::io::stderr)
            .try_init();
    }
    let files = discover_files(&arguments.paths)?;

    let config = DatasourceConfig::load(&arguments.configs, &arguments.profiles)?;
    let runtime = config.runtime();
    let compile = CompileOptions {
        catalog: (!arguments.check
            || !arguments.configs.is_empty()
            || !arguments.profiles.is_empty())
        .then(|| runtime.catalog()),
        ..Default::default()
    };
    let mut prepared = Vec::new();
    let mut checks = SuiteReport {
        schema_version: 1,
        success: true,
        files: vec![],
    };
    for file in files {
        let result = prepare(&file, &arguments, &compile);
        let check = match result {
            Ok(plan) => {
                let (name, step_count) = match &plan {
                    Prepared::Flow(p) => (p.name().to_owned(), p.step_count()),
                    Prepared::Http(p, _) => (file.path.display().to_string(), p.step_count()),
                };
                if arguments.check && !arguments.json {
                    let unit = if file.kind == FileKind::Http {
                        "requests"
                    } else {
                        "steps"
                    };
                    println!("OK: {name} ({step_count} {unit})");
                }
                prepared.push((file.path.clone(), plan));
                CheckReport {
                    success: true,
                    name: Some(name),
                    step_count: Some(step_count),
                    error: None,
                }
            }
            Err(error) => {
                checks.success = false;
                if !arguments.json {
                    eprintln!("{error}");
                }
                CheckReport {
                    success: false,
                    name: None,
                    step_count: None,
                    error: Some(error),
                }
            }
        };
        checks.files.push(FileReport {
            path: file.path.display().to_string(),
            report: check,
        });
    }
    if arguments.check || !checks.success {
        if arguments.json {
            print_json(&checks)?;
        }
        if !checks.success {
            return Err("static check failed".into());
        }
        return Ok(true);
    }

    let client = LazyRequestClient::new(concat!("postman-g/", env!("CARGO_PKG_VERSION")));
    let options = RequestOptions {
        timeout_ms: arguments.timeout_ms,
        redirect_policy: if arguments.follow_redirects {
            RedirectPolicy::Follow
        } else {
            RedirectPolicy::DoNotFollow
        },
        ..RequestOptions::default()
    };
    let mut reports = Vec::new();
    for (path, plan) in prepared {
        let mut progress_started = false;
        let report = match plan {
            Prepared::Http(plan, inputs) => {
                run_flow_plan(client.clone(), plan, inputs, options).await
            }
            Prepared::Flow(plan) => {
                run_compiled_flow(
                    client.clone(),
                    plan,
                    &arguments.variables,
                    MultiSession {
                        request_options: options,
                        sql: Some(runtime.clone()),
                        ..Default::default()
                    },
                    |progress| {
                        if !arguments.json {
                            if !progress_started {
                                eprintln!("\n==> {}", path.display());
                                progress_started = true;
                            }
                            eprintln!("{progress}");
                        }
                    },
                )
                .await
            }
        }
        .map_err(|e| format!("{}: {e}", path.display()))?;
        reports.push(FileReport {
            path: path.display().to_string(),
            report,
        });
    }
    let report = SuiteReport {
        schema_version: 1,
        success: reports.iter().all(|file| {
            file.report.success
                && (!arguments.strict
                    || file
                        .report
                        .outcomes
                        .as_ref()
                        .is_none_or(|o| o.counts.xpass == 0))
        }),
        files: reports,
    };

    if arguments.json {
        print_json(&report)?;
    } else {
        print_human_report(&report);
    }

    Ok(report.success)
}

#[derive(Serialize)]
struct CheckReport {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}
fn print_json(report: &impl Serialize) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(report).map_err(|_| "could not serialize report")?
    );
    Ok(())
}
enum Prepared {
    Http(FlowPlan, FlowInputs),
    Flow(CompiledFlow),
}
fn prepare(
    file: &DiscoveredFile,
    arguments: &RunArguments,
    options: &CompileOptions,
) -> Result<Prepared, String> {
    let source = match (&arguments.root, file.kind) {
        // The compiler reads the authoritative entry through its pinned workspace.
        (Some(_), FileKind::Flow) => String::new(),
        (Some(root), FileKind::Http) => read_source_in_workspace(&file.path, root)?,
        (None, _) => fs::read_to_string(&file.path)
            .map_err(|e| format!("cannot read {}: {e}", file.path.display()))?,
    };
    match file.kind {
        FileKind::Flow => {
            prepare_flow_in_workspace(&source, &file.path, arguments.root.as_deref(), options)
                .map(Prepared::Flow)
        }
        FileKind::Http => {
            let file_data =
                parse_http_file(&source).map_err(|e| format!("{}:{e}", file.path.display()))?;
            let empty = BTreeMap::new();
            let (plan, inputs) = prepare_http_file(
                &file_data,
                if arguments.check {
                    &empty
                } else {
                    &arguments.variables
                },
            )
            .map_err(|e| format!("{}:{e}", file.path.display()))?;
            Ok(Prepared::Http(plan, inputs))
        }
    }
}

fn parse_arguments(arguments: Vec<String>) -> Result<RunArguments, String> {
    let mut arguments = arguments.into_iter();
    let mut check = match arguments.next().as_deref() {
        Some("run") => false,
        Some("check") => true,
        Some(command) => return Err(format!("unknown command `{command}`\n{USAGE}")),
        None => return Err(USAGE.to_owned()),
    };
    let mut paths = Vec::new();
    let mut root = None;
    let mut variables = BTreeMap::new();
    let mut timeout_ms = None;
    let mut follow_redirects = true;
    let mut json = false;
    let mut configs = Vec::new();
    let mut profiles = Vec::new();
    let mut verbose = false;
    let mut strict = false;

    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "-v" | "--verbose" => verbose = true,
            "--strict" => strict = true,
            "--var" | "--input" => {
                let assignment = arguments
                    .next()
                    .ok_or_else(|| format!("`{argument}` requires `name=value`"))?;
                let (name, value) = assignment
                    .split_once('=')
                    .ok_or_else(|| format!("`{argument}` requires `name=value`"))?;
                if name.is_empty() {
                    return Err(format!("`{argument}` name cannot be empty"));
                }
                variables.insert(name.to_owned(), value.to_owned());
            }
            "--root" => {
                root = Some(PathBuf::from(
                    arguments
                        .next()
                        .ok_or("--root requires a workspace directory")?,
                ))
            }
            "--datasources" => configs.push(PathBuf::from(
                arguments
                    .next()
                    .ok_or("--datasources requires a config file")?,
            )),
            "--datasource" => profiles.push(
                arguments
                    .next()
                    .ok_or("--datasource requires a named profile")?,
            ),
            "--check" => check = true,
            "--timeout-ms" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "`--timeout-ms` requires an integer".to_owned())?;
                let value = value.parse::<u64>().map_err(|_| {
                    format!("invalid `--timeout-ms` value `{value}`: expected an integer")
                })?;
                if value == 0 {
                    return Err("`--timeout-ms` must be greater than zero".to_owned());
                }
                timeout_ms = Some(value);
            }
            "--no-follow-redirects" => follow_redirects = false,
            "--json" => json = true,
            option if option.starts_with('-') => {
                return Err(format!("unknown option `{option}`\n{USAGE}"))
            }
            path => paths.push(PathBuf::from(path)),
        }
    }

    if paths.is_empty() {
        return Err(format!(
            "missing .http or .http.yml file or directory path\n{USAGE}"
        ));
    }

    Ok(RunArguments {
        paths,
        root,
        configs,
        profiles,
        variables,
        timeout_ms,
        follow_redirects,
        json,
        check,
        verbose,
        strict,
    })
}

fn classify_file(path: &Path) -> Option<FileKind> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.ends_with(".http.yml")
        || name.ends_with(".http.yaml")
        || name.ends_with(".flow.yml")
        || name.ends_with(".flow.yaml")
    {
        Some(FileKind::Flow)
    } else if name.ends_with(".http") {
        Some(FileKind::Http)
    } else {
        None
    }
}

fn discover_files(paths: &[PathBuf]) -> Result<Vec<DiscoveredFile>, String> {
    let mut files = BTreeSet::new();
    for path in paths {
        collect_files(path, &mut files)?;
    }
    if files.is_empty() {
        return Err("no .http or .http.yml files were found in the supplied paths".to_owned());
    }
    Ok(files.into_iter().collect())
}

fn collect_files(path: &Path, files: &mut BTreeSet<DiscoveredFile>) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if metadata.is_file() {
        let kind = classify_file(path)
            .ok_or_else(|| format!("{} is not a .http or .http.yml file", path.display()))?;
        files.insert(DiscoveredFile {
            path: path.to_path_buf(),
            kind,
        });
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(format!(
            "{} is neither a file nor a directory",
            path.display()
        ));
    }

    let mut entries = fs::read_dir(path)
        .map_err(|error| format!("cannot read directory {}: {error}", path.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot read directory {}: {error}", path.display()))?;
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", entry.path().display()))?;
        if file_type.is_symlink() {
            continue;
        }
        let entry_path = entry.path();
        if file_type.is_dir() {
            collect_files(&entry_path, files)?;
        } else if let Some(kind) = classify_file(&entry_path) {
            files.insert(DiscoveredFile {
                path: entry_path,
                kind,
            });
        }
    }
    Ok(())
}

fn print_human_report(report: &SuiteReport) {
    for file in &report.files {
        println!("\n==> {}", file.path);
        for request in &file.report.requests {
            let marker = if let Some(c) = request.classification {
                match c {
                    postman_flow::kernel::StepClassificationKind::Blocked
                    | postman_flow::kernel::StepClassificationKind::SkippedPrecondition => {
                        "BLOCKED"
                    }
                    postman_flow::kernel::StepClassificationKind::Xfail => "XFAIL",
                    postman_flow::kernel::StepClassificationKind::Xpass => "XPASS",
                    _ if request.skipped => "SKIPPED",
                    _ if request.success => "PASS",
                    _ => "FAIL",
                }
            } else if request.skipped {
                "SKIPPED"
            } else if request.success {
                "PASS"
            } else {
                "FAIL"
            };
            match (request.status, request.elapsed_ms) {
                (Some(status), Some(elapsed_ms)) => {
                    println!(
                        "{marker} {} — {status} ({elapsed_ms} ms)",
                        request.display_name()
                    );
                }
                _ => println!("{marker} {}", request.display_name()),
            }
            for assertion in &request.assertions {
                let assertion_marker = if assertion.success { "PASS" } else { "FAIL" };
                println!("  {assertion_marker} {}", assertion.expression);
                if let Some(message) = &assertion.message {
                    println!("    {message}");
                }
            }
            for capture in &request.captures {
                println!("  CAPTURE {capture}");
            }
            if let Some(error) = &request.error {
                println!("  {error}");
            }
        }
        for loop_report in &file.report.loops {
            println!("{}", loop_report.summary());
            for iteration in &loop_report.iterations {
                let marker = if iteration.blocked {
                    "BLOCKED"
                } else if iteration.success {
                    "PASS"
                } else {
                    "FAIL"
                };
                println!(
                    "  {marker} iteration {} ({} ms)",
                    iteration.iteration, iteration.elapsed_ms
                );
                if let Some(interval_ms) = iteration.wait_interval_ms {
                    println!(
                        "    WAIT {} ms (interval {interval_ms} ms)",
                        iteration.wait_elapsed_ms.unwrap_or(0)
                    );
                }
                if let Some(error) = &iteration.error {
                    println!("    {error}");
                }
            }
            for capture in &loop_report.captures {
                println!("  CAPTURE {capture}");
            }
            if let Some(error) = &loop_report.error {
                println!("  {error}");
            }
        }
        if let Some(outcome) = file.report.outcome {
            println!(
                "  OUTCOME {}",
                serde_json::to_value(outcome).unwrap().as_str().unwrap()
            );
            for step in &file.report.steps {
                let marker = match step.status {
                    StepStatus::Succeeded => "PASS",
                    StepStatus::Skipped => "SKIPPED",
                    StepStatus::Failed => "FAIL",
                    StepStatus::Blocked => "BLOCKED",
                    StepStatus::Xfail => "XFAIL",
                    StepStatus::Xpass => "XPASS",
                    StepStatus::Cancelled => "CANCELLED",
                };
                let kind = match step.kind {
                    StepKind::Assert => "assert",
                    StepKind::Group => "group",
                    StepKind::Subflow => "subflow",
                    StepKind::Http => "http",
                    StepKind::Sql => "sql",
                    StepKind::SqlTransaction => "sql_transaction",
                    StepKind::ForEach => "for_each",
                    StepKind::RepeatUntil => "repeat_until",
                    StepKind::IterationOutcome => "iteration_outcome",
                };
                println!("  {marker} {} ({kind})", step.step_id);
                if let Some(classification) = &step.classification {
                    if let Some(reason) = &classification.reason {
                        println!("    {reason}");
                    }
                    if let Some(issue) = &classification.known_issue {
                        println!(
                            "    {}: {} [{}: {}]",
                            issue.reference,
                            issue.reason,
                            issue.expected_code,
                            issue.expected_assertions.join(", ")
                        );
                        if let Some(failure) = &issue.original_failure {
                            println!("    Original [{}] {}", failure.code, failure.message);
                        }
                    }
                }
            }
            if let Some(outcomes) = &file.report.outcomes {
                let c = &outcomes.counts;
                println!(
                    "  COUNTS pass={} fail={} blocked={} skipped={} xfail={} xpass={} cancelled={}",
                    c.passed, c.failed, c.blocked, c.skipped, c.xfail, c.xpass, c.cancelled
                );
            }
            for failure in &file.report.failures {
                println!(
                    "  {} [{}] {}",
                    failure.failed_step, failure.code, failure.message
                );
            }
            for cleanup in &file.report.cleanup {
                println!(
                    "  CLEANUP {} {} ({} failures)",
                    cleanup.step_id,
                    if cleanup.success { "PASS" } else { "FAIL" },
                    cleanup.failure_count
                );
            }
        }
        for (name, value) in &file.report.outputs {
            println!("  OUTPUT {name}: {value}");
        }
    }

    let passed = report
        .files
        .iter()
        .flat_map(|file| &file.report.requests)
        .filter(|request| request.success && !request.skipped)
        .count();
    let skipped = report
        .files
        .iter()
        .flat_map(|file| &file.report.requests)
        .filter(|request| request.skipped)
        .count();
    let total = report
        .files
        .iter()
        .map(|file| file.report.requests.len())
        .sum::<usize>();
    let loops = report
        .files
        .iter()
        .flat_map(|file| &file.report.loops)
        .collect::<Vec<_>>();
    let loop_summary = if loops.is_empty() {
        String::new()
    } else {
        let passed = loops
            .iter()
            .filter(|item| item.success && !item.skipped)
            .count();
        let skipped = loops.iter().filter(|item| item.skipped).count();
        format!(
            "; {passed}/{} loop(s) passed, {skipped} skipped",
            loops.len()
        )
    };
    if skipped > 0 {
        println!(
            "\n{}: {passed}/{total} request(s) passed, {skipped} skipped across {} file(s){loop_summary}",
            if report.success { "PASS" } else { "FAIL" },
            report.files.len()
        );
    } else {
        println!(
            "\n{}: {passed}/{total} request(s) passed across {} file(s){loop_summary}",
            if report.success { "PASS" } else { "FAIL" },
            report.files.len()
        );
    }
}
