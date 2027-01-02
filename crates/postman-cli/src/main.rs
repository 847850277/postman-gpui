use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use postman_cli::{
    classify_file, parse_http_file, prepare_http_file, run_compiled_flow_with_trace,
    run_flow_plan_with_trace, supported_suffix_list, FileKind, RunReport, StepStatus,
};
use postman_flow::{
    files::FileLoader,
    kernel::FlowInputs,
    multi::{CompileOptions, CompiledFlow, DatasourceConfig, MultiSession, StepKind},
};
use postman_http::request::{RedirectPolicy, RequestOptions};
use postman_request::RequestClient;
use serde::Serialize;

const USAGE: &str = "Usage: postman-g check <file-or-directory>... [--datasources FILE]... [--datasource name={profile}]... [--json] [--root DIR] [--print-merged]
       postman-g run <file-or-directory>... [--check] [--root DIR] [--datasources FILE]... [--datasource name={profile}]... [--var name=value]... [--input name=value]... [--timeout-ms N] [--no-follow-redirects] [--json] [--trace-out FILE] [-v|--verbose]
       postman-g mcp [FLAGS...]  (see postman-g mcp --help)";

struct RunArguments {
    paths: Vec<PathBuf>,
    root: Option<PathBuf>,
    print_merged: bool,
    configs: Vec<PathBuf>,
    profiles: Vec<String>,
    variables: BTreeMap<String, String>,
    timeout_ms: Option<u64>,
    follow_redirects: bool,
    json: bool,
    check: bool,
    verbose: bool,
    trace_out: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DiscoveredFile {
    path: PathBuf,
    kind: FileKind,
}

#[derive(Serialize)]
struct SuiteReport<R = RunReport> {
    // Version of the CLI report envelope, independent of the Flow DSL.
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
    let mut args = env::args().skip(1).peekable();
    if args.next_if(|arg| arg == "mcp").is_some() {
        return postman_flow_mcp::run_cli("postman-g mcp", args).await;
    }
    match execute(args.collect()).await {
        Ok(success) if success => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(1),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}

// Publish only a complete document. The destination never belongs to the
// cleanup guard, even if another process creates it while the suite runs.
struct TraceFile<'a> {
    destination: &'a Path,
    staging: PathBuf,
    writer: Option<BufWriter<fs::File>>,
}

impl<'a> TraceFile<'a> {
    fn create(destination: &'a Path) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // Path::file_name normalizes trailing separators and "/.". Inspect
        // the spelling too, before metadata lookup can follow a dangling link.
        if destination.file_name().is_none()
            || matches!(
                destination
                    .to_string_lossy()
                    .rsplit(std::path::is_separator)
                    .next(),
                Some("" | ".")
            )
        {
            return Err("--trace-out requires a new file path".into());
        }
        let error = |e| format!("cannot create trace {}: {e}", destination.display());
        match fs::symlink_metadata(destination) {
            Ok(_) => return Err(error(std::io::ErrorKind::AlreadyExists.into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(error(e)),
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        loop {
            let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
            let staging = destination
                .with_file_name(format!(".postman-trace-{}-{nonce}.tmp", std::process::id()));
            if staging == destination {
                continue;
            }
            match options.open(&staging) {
                Ok(file) => {
                    return Ok(Self {
                        destination,
                        staging,
                        writer: Some(BufWriter::new(file)),
                    })
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(error(e)),
            }
        }
    }

    fn writer(&mut self) -> &mut BufWriter<fs::File> {
        self.writer.as_mut().expect("trace is still being written")
    }

    fn finish(mut self) -> std::io::Result<()> {
        self.writer().flush()?;
        self.writer().get_ref().sync_all()?;
        self.writer.take();
        fs::hard_link(&self.staging, self.destination)
    }
}

impl Drop for TraceFile<'_> {
    fn drop(&mut self) {
        self.writer.take();
        if let Err(error) = fs::remove_file(&self.staging) {
            eprintln!(
                "cannot remove trace staging file {}: {error}",
                self.staging.display()
            );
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
        postman_flow_mcp::init_cli_tracing(tracing_subscriber::EnvFilter::new(
            "postman_flow=debug,postman_cli=debug,info",
        ));
    } else if env::var_os("RUST_LOG").is_some() {
        postman_flow_mcp::init_cli_tracing(tracing_subscriber::EnvFilter::from_default_env());
    }
    let files = if arguments.root.is_some() {
        arguments
            .paths
            .iter()
            .map(|path| {
                Ok(DiscoveredFile {
                    path: path.clone(),
                    kind: classify_file(path).ok_or_else(|| {
                        format!(
                            "--root requires explicit {} file paths",
                            supported_suffix_list()
                        )
                    })?,
                })
            })
            .collect::<Result<BTreeSet<_>, String>>()?
            .into_iter()
            .collect::<Vec<_>>()
    } else {
        discover_files(&arguments.paths)?
    };
    if arguments.print_merged && (files.len() != 1 || files[0].kind != FileKind::Flow) {
        return Err("--print-merged requires exactly one YAML flow file".into());
    }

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
                if arguments.check && !arguments.json && !arguments.print_merged {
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

    let client = RequestClient::try_new(concat!("postman-g/", env!("CARGO_PKG_VERSION")))
        .map_err(|error| format!("cannot initialize HTTP transport: {error}"))?;
    let options = RequestOptions {
        timeout_ms: arguments.timeout_ms,
        redirect_policy: if arguments.follow_redirects {
            RedirectPolicy::Follow
        } else {
            RedirectPolicy::DoNotFollow
        },
        ..RequestOptions::default()
    };
    // Check the destination before any requests or writes. Stream one bounded
    // trace per file, in report order, without exporting even the file paths.
    let suite = prepared.len() > 1;
    let mut traces = arguments
        .trace_out
        .as_deref()
        .map(TraceFile::create)
        .transpose()?;
    // A failed trace is never published. Keep its first error while the
    // remaining suite files and the normal report run to completion.
    let mut trace_result: std::io::Result<()> = Ok(());
    let mut reports = Vec::new();
    for (path, plan) in prepared {
        let mut progress_started = false;
        let (report, trace) = match plan {
            Prepared::Http(plan, inputs) => {
                run_flow_plan_with_trace(
                    client.clone(),
                    plan,
                    inputs,
                    options,
                    Some(runtime.clone()),
                )
                .await
            }
            Prepared::Flow(plan) => {
                run_compiled_flow_with_trace(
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
        if let Some(file) = &mut traces {
            trace_result = trace_result.and_then(|()| {
                let writer = file.writer();
                if suite {
                    writer.write_all(if reports.is_empty() { b"[" } else { b"," })?;
                }
                serde_json::to_writer(writer, &trace).map_err(Into::into)
            });
        }
        if arguments.verbose {
            for request in &report.requests {
                if let Some(status) = request.status {
                    eprintln!("HTTP response received · status {status}");
                }
            }
        }
        reports.push(FileReport {
            path: path.display().to_string(),
            report,
        });
    }
    if let Some(mut file) = traces {
        trace_result = trace_result.and_then(|()| {
            if suite {
                file.writer().write_all(b"]")?;
            }
            file.finish()
        });
    }
    let report = SuiteReport {
        schema_version: 1,
        success: reports.iter().all(|file| file.report.success),
        files: reports,
    };

    if arguments.json {
        print_json(&report)?;
    } else {
        print_human_report(&report);
    }

    trace_result.map_err(|e| format!("cannot write trace: {e}"))?;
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
    Http(CompiledFlow, FlowInputs),
    Flow(CompiledFlow),
}
fn prepare(
    file: &DiscoveredFile,
    arguments: &RunArguments,
    options: &CompileOptions,
) -> Result<Prepared, String> {
    match file.kind {
        FileKind::Flow => {
            let (root, path) = if let Some(root) = &arguments.root {
                (root.as_path(), file.path.as_path())
            } else {
                (
                    file.path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new(".")),
                    Path::new(file.path.file_name().ok_or("missing flow filename")?),
                )
            };
            let merged = FileLoader::new(root)?
                .load(path.to_str().ok_or("flow path must be UTF-8")?)
                .map_err(|e| e.to_string())?;
            let plan = postman_cli::compile_flow(&merged.yaml, options)
                .map_err(|e| merged.describe(&e))?;
            if arguments.print_merged {
                print!("{}", merged.yaml);
            }
            Ok(Prepared::Flow(plan))
        }
        FileKind::Http => {
            let source = if let Some(root) = &arguments.root {
                FileLoader::new(root)?.read(file.path.to_str().ok_or("file path must be UTF-8")?)?
            } else {
                fs::read_to_string(&file.path)
                    .map_err(|e| format!("cannot read {}: {e}", file.path.display()))?
            };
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

/// Options the parser recognizes. Used where a value is expected: seeing one of these means the
/// previous option's value was forgotten, and consuming it would hide the mistake.
fn is_known_option(token: &str) -> bool {
    matches!(
        token,
        "--root"
            | "--print-merged"
            | "-v"
            | "--verbose"
            | "--var"
            | "--input"
            | "--datasources"
            | "--datasource"
            | "--check"
            | "--timeout-ms"
            | "--no-follow-redirects"
            | "--trace-out"
            | "--json"
            | "-h"
            | "--help"
    )
}

/// The next argument as an option's value, unless it is another option.
fn value_after(
    arguments: &mut impl Iterator<Item = String>,
    option: &str,
    expected: &str,
) -> Result<String, String> {
    match arguments.next() {
        Some(value) if !is_known_option(&value) => Ok(value),
        _ => Err(format!("{option} requires {expected}")),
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
    let mut variables = BTreeMap::new();
    let mut timeout_ms = None;
    let mut follow_redirects = true;
    let mut json = false;
    let mut configs = Vec::new();
    let mut profiles = Vec::new();
    let mut verbose = false;
    let mut trace_out = None;
    let mut root = None;
    let mut print_merged = false;

    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--root" => {
                root = Some(PathBuf::from(value_after(
                    &mut arguments,
                    "--root",
                    "a directory",
                )?))
            }
            "--print-merged" => print_merged = true,
            "-v" | "--verbose" => verbose = true,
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
            "--datasources" => configs.push(PathBuf::from(value_after(
                &mut arguments,
                "--datasources",
                "a config file",
            )?)),
            "--datasource" => profiles.push(value_after(
                &mut arguments,
                "--datasource",
                "a named profile",
            )?),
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
            "--trace-out" => {
                if trace_out.is_some() {
                    return Err("--trace-out can only be specified once".into());
                }
                trace_out = Some(PathBuf::from(value_after(
                    &mut arguments,
                    "--trace-out",
                    "a new file path",
                )?));
            }
            option if option.starts_with('-') => {
                return Err(format!("unknown option `{option}`\n{USAGE}"))
            }
            path => paths.push(PathBuf::from(path)),
        }
    }

    if paths.is_empty() {
        return Err(format!(
            "missing {} file or directory path\n{USAGE}",
            supported_suffix_list()
        ));
    }

    if print_merged && (!check || json) {
        return Err("--print-merged requires check (or run --check), without --json".into());
    }
    if check && trace_out.is_some() {
        return Err("--trace-out requires run without --check".into());
    }
    Ok(RunArguments {
        trace_out,
        paths,
        root,
        print_merged,
        configs,
        profiles,
        variables,
        timeout_ms,
        follow_redirects,
        json,
        check,
        verbose,
    })
}

fn discover_files(paths: &[PathBuf]) -> Result<Vec<DiscoveredFile>, String> {
    let mut files = BTreeSet::new();
    for path in paths {
        collect_files(path, &mut files)?;
    }
    if files.is_empty() {
        return Err(format!(
            "no {} files were found in the supplied paths",
            supported_suffix_list()
        ));
    }
    Ok(files.into_iter().collect())
}

fn collect_files(path: &Path, files: &mut BTreeSet<DiscoveredFile>) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if metadata.is_file() {
        let kind = classify_file(path).ok_or_else(|| {
            format!(
                "{} is not a {} file",
                path.display(),
                supported_suffix_list()
            )
        })?;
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
            let marker = if request.skipped {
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
                let marker = if iteration.success { "PASS" } else { "FAIL" };
                println!(
                    "  {marker} iteration {} ({} ms)",
                    iteration.iteration, iteration.elapsed_ms
                );
                if let Some(interval_ms) = iteration.wait_interval_ms {
                    let measured = iteration
                        .wait_elapsed_ms
                        .map_or_else(|| "unavailable".into(), |ms| format!("{ms} ms"));
                    println!("    WAIT {measured} (interval {interval_ms} ms)");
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
                };
                let kind = match step.kind {
                    StepKind::Http => "http",
                    StepKind::Sql => "sql",
                    StepKind::SqlTransaction => "sql_transaction",
                    StepKind::ForEach => "for_each",
                    StepKind::RepeatUntil => "repeat_until",
                    StepKind::IterationOutcome => "iteration_outcome",
                };
                println!("  {marker} {} ({kind})", step.step_id);
            }
            for failure in &file.report.failures {
                println!(
                    "  {} [{}] {}",
                    failure.failed_step, failure.code, failure.message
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

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_SUFFIXES: [&str; 5] = [
        ".http",
        ".http.yml",
        ".http.yaml",
        ".flow.yml",
        ".flow.yaml",
    ];

    #[test]
    fn trace_publication_never_replaces_a_concurrent_destination() {
        let directory = tempfile::tempdir().unwrap();
        let dest = directory.path().join("run.json");
        for publish in [true, false] {
            let path = dest.with_extension(if publish { "publish" } else { "abort" });
            let mut trace = TraceFile::create(&path).unwrap();
            let staging = trace.staging.clone();
            trace.writer().write_all(b"{}").unwrap();
            assert!(!path.exists());
            fs::write(&path, b"unrelated").unwrap();
            if publish {
                assert_eq!(
                    trace.finish().unwrap_err().kind(),
                    std::io::ErrorKind::AlreadyExists
                );
            } else {
                drop(trace);
            }
            assert!(!staging.exists());
            assert_eq!(fs::read(&path).unwrap(), b"unrelated");
            assert!(TraceFile::create(&path).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_created_during_a_run_is_never_removed() {
        let directory = tempfile::tempdir().unwrap();
        let dest = directory.path().join("run.json");
        let trace = TraceFile::create(&dest).unwrap();
        let other = directory.path().join("other");
        fs::write(&other, b"unrelated").unwrap();
        std::os::unix::fs::symlink(&other, &dest).unwrap();
        assert!(trace.finish().is_err());
        assert!(dest.is_symlink());
        assert_eq!(fs::read(&dest).unwrap(), b"unrelated");
    }

    /// The suffixes a message names, each as a whole entry, so `.http.yaml` does not also count
    /// as `.http`.
    fn listed_suffixes(message: &str) -> BTreeSet<&str> {
        message
            .split(|c: char| c.is_whitespace() || c == ',' || c == '(' || c == ')')
            .filter(|token| token.starts_with('.'))
            .collect()
    }

    fn assert_lists_every_suffix(message: &str) {
        let listed = listed_suffixes(message);
        for suffix in ALL_SUFFIXES {
            assert!(
                listed.contains(suffix),
                "`{suffix}` is missing from: {message}"
            );
        }
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn suffix_matching_counts_only_whole_entries() {
        assert!(!listed_suffixes("a .http.yaml file").contains(".http"));
        assert!(listed_suffixes("a .http, .http.yml or .flow.yaml file").contains(".http"));
    }

    #[test]
    fn missing_path_lists_every_suffix_and_keeps_the_usage() {
        let Err(error) = parse_arguments(args(&["check"])) else {
            panic!("a check without paths should fail");
        };

        assert_lists_every_suffix(&error);
        assert!(error.contains(USAGE), "{error}");
    }

    #[test]
    fn directory_without_matching_files_lists_every_suffix() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("README.md"), "notes").unwrap();

        let error = discover_files(&[directory.path().to_path_buf()]).unwrap_err();

        assert!(error.contains("no "), "{error}");
        assert_lists_every_suffix(&error);
    }

    #[test]
    fn unsupported_file_lists_every_suffix_and_names_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("README.md");
        fs::write(&file, "notes").unwrap();

        let error = discover_files(std::slice::from_ref(&file)).unwrap_err();

        assert!(error.contains(&file.display().to_string()), "{error}");
        assert_lists_every_suffix(&error);
    }

    #[tokio::test]
    async fn unsupported_explicit_path_with_root_lists_every_suffix() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("README.md");
        fs::write(&file, "notes").unwrap();
        let root = directory.path().display().to_string();
        let file = file.display().to_string();

        let error = execute(args(&["check", &file, "--root", &root]))
            .await
            .unwrap_err();

        assert!(error.contains("--root requires explicit"), "{error}");
        assert_lists_every_suffix(&error);
    }

    #[test]
    fn every_supported_suffix_keeps_its_kind() {
        let cases = [
            ("a.http", Some(FileKind::Http)),
            ("a.http.yml", Some(FileKind::Flow)),
            ("a.http.yaml", Some(FileKind::Flow)),
            ("a.flow.yml", Some(FileKind::Flow)),
            ("a.flow.yaml", Some(FileKind::Flow)),
            ("a.yml", None),
            ("a.yaml", None),
            ("README.md", None),
        ];
        for (name, kind) in cases {
            assert_eq!(classify_file(Path::new(name)), kind, "{name}");
        }
    }

    #[test]
    fn a_value_option_followed_by_another_option_reports_the_missing_value() {
        let cases = [
            (
                vec!["check", "example.flow.yml", "--root", "--json"],
                "--root",
                "directory",
            ),
            (
                vec!["check", "example.flow.yml", "--root", "-v"],
                "--root",
                "directory",
            ),
            (
                vec!["check", "example.flow.yml", "--datasources", "--json"],
                "--datasources",
                "config file",
            ),
            (
                vec!["run", "example.flow.yml", "--datasource", "--verbose"],
                "--datasource",
                "profile",
            ),
        ];
        for (arguments, option, expected) in cases {
            let Err(error) = parse_arguments(args(&arguments)) else {
                panic!("{} should fail", arguments.join(" "));
            };
            assert!(error.contains(option), "{error}");
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn value_options_still_accept_real_values() {
        let arguments = parse_arguments(args(&[
            "check",
            "example.flow.yml",
            "--root",
            "./flows",
            "--json",
        ]))
        .expect("a directory followed by --json should parse");
        assert_eq!(arguments.root, Some(PathBuf::from("./flows")));
        assert!(arguments.json);

        let arguments = parse_arguments(args(&["check", "example.flow.yml", "--root", "./--json"]))
            .expect("an explicit relative path should parse");
        assert_eq!(arguments.root, Some(PathBuf::from("./--json")));

        let arguments =
            parse_arguments(args(&["run", "example.flow.yml", "--input", "name=--json"]))
                .expect("an assignment value should be kept");
        assert_eq!(
            arguments.variables.get("name").map(String::as_str),
            Some("--json")
        );
    }

    #[test]
    fn repeated_datasource_options_are_kept() {
        let arguments = parse_arguments(args(&[
            "check",
            "example.flow.yml",
            "--datasources",
            "one.yml",
            "--datasources",
            "two.yml",
            "--datasource",
            "prod",
        ]))
        .expect("datasources should parse");
        assert_eq!(
            arguments.configs,
            vec![PathBuf::from("one.yml"), PathBuf::from("two.yml")]
        );
        assert_eq!(arguments.profiles, vec!["prod".to_owned()]);
    }
}
