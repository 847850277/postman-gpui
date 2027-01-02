use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

struct Server {
    host: String,
    stopped: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn new(states: Vec<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let thread = thread::spawn(move || {
            let mut states = states.into_iter();
            while !stop.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(error) => panic!("accept failed: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let mut chunk = [0; 1024];
                    let count = stream.read(&mut chunk).unwrap();
                    assert_ne!(count, 0, "client closed before sending headers");
                    request.extend_from_slice(&chunk[..count]);
                }
                assert!(request.starts_with(b"GET /task "));
                let state = states.next().expect("unexpected extra request");
                let body = format!(r#"{{"state":"{state}"}}"#);
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        Self {
            host,
            stopped,
            thread: Some(thread),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Err(error) = self.thread.take().unwrap().join() {
            if !thread::panicking() {
                std::panic::resume_unwind(error);
            }
        }
    }
}

#[test]
fn cli_outputs_loop_progress_human_summaries_and_clean_json_with_correct_exit_codes() {
    for (states, reason, exit_code) in [
        (vec!["pending", "done"], "condition_met", 0),
        (vec!["pending", "pending", "pending"], "max_iterations", 1),
    ] {
        for json_mode in [false, true] {
            let server = Server::new(states.clone());
            let mut command = Command::new(env!("CARGO_BIN_EXE_postman-g"));
            command
                .env_remove("RUST_LOG")
                .arg("run")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/poll.http.yml"))
                .arg("--input")
                .arg(format!("host={}", server.host));
            if json_mode {
                command.arg("--json");
            }
            let output = command.output().unwrap();
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(exit_code), "{stdout}\n{stderr}");
            if json_mode {
                assert!(stderr.is_empty(), "{stderr}");
                let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(report["schema_version"], 1);
                assert_eq!(report["success"], exit_code == 0);
                let file = &report["files"][0]["report"];
                assert_eq!(file["requests"].as_array().unwrap().len(), states.len());
                assert_eq!(file["loops"][0]["reason"], reason);
                assert_eq!(file["loops"][0]["total_executed"], states.len());
                assert_eq!(file["requests"][1]["loop_path"][0]["iteration"], 2);
            } else {
                assert!(
                    stderr.contains("LOOP wait-task [1/3] — running"),
                    "{stderr}"
                );
                assert!(
                    stderr.contains("WAIT wait-task [1/3] — interval 5 ms"),
                    "{stderr}"
                );
                assert!(stderr.contains(reason), "{stderr}");
                assert!(stdout.contains("wait-task[2/3] > query — 200"), "{stdout}");
                assert!(
                    stdout.contains(&format!("LOOP wait-task [{}/3] — {reason}", states.len())),
                    "{stdout}"
                );
                assert!(stdout.contains("PASS iteration 1"), "{stdout}");
                assert!(stdout.contains("(interval 5 ms)"), "{stdout}");
                assert!(
                    stdout.contains(&format!("{0}/{0} request(s) passed", states.len())),
                    "{stdout}"
                );
                assert!(
                    stdout.contains(if exit_code == 0 {
                        "1/1 loop(s) passed"
                    } else {
                        "0/1 loop(s) passed"
                    }),
                    "{stdout}"
                );
            }
        }
    }
}

#[test]
fn trace_file_is_separate_bounded_and_contains_no_authored_labels_or_values() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("CANARY.flow.yml");
    let trace = directory.path().join("trace.json");
    std::fs::write(
        &source,
        r#"
schema_version: 2
flow:
  name: CANARY
  steps:
    - id: skip_CANARY
      kind: http
      when: {eq: [{literal: true}, {literal: false}]}
      method: GET
      url: 'https://CANARY.test'
  outputs: [{name: token, value: {literal: secret_CANARY}}]
"#,
    )
    .unwrap();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-g"));
        cmd.env_remove("RUST_LOG")
            .arg("run")
            .arg(&source)
            .arg("--json");
        cmd
    };
    let baseline = command().output().unwrap();
    assert!(baseline.status.success());
    assert!(!trace.exists());
    let output = command().arg("--trace-out").arg(&trace).output().unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stderr.is_empty());
    assert_eq!(baseline.stdout, output.stdout);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert!(report["files"][0]["report"].get("trace").is_none());
    let bytes = std::fs::read(&trace).unwrap();
    let detail: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(detail["summary"]["outcome"], "succeeded");
    assert_eq!(detail["spans"][1]["skipped"], true);
    assert!(detail["spans"][1]["duration_ms"].is_number());
    assert!(detail["spans"][1]["events"]
        .to_string()
        .contains("flow.decision.result"));
    assert!(!detail.to_string().contains("CANARY"));
    assert!(bytes.len() <= detail["retained_bytes"].as_u64().unwrap() as usize);
    assert!(bytes.len() <= postman_flow::multi::TraceLimits::default().max_bytes);
    // Refuse to truncate any existing file, including an input.
    let before = std::fs::read(&source).unwrap();
    assert_eq!(
        command()
            .arg("--trace-out")
            .arg(&source)
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

#[test]
fn suite_traces_follow_report_order_and_preserve_failure_exit_code() {
    let directory = tempfile::tempdir().unwrap();
    let trace = directory.path().join("suite.json");
    for (file, condition) in [
        ("a.flow.yml", "gt: [{literal: {}}, {literal: 0}]"),
        ("b.flow.yml", "eq: [{literal: 1}, {literal: 1}]"),
    ] {
        std::fs::write(directory.path().join(file), format!(
            "schema_version: 2\nflow:\n  name: example\n  steps: [{{id: state, kind: iteration_outcome, when: {{{condition}}}}}]\n"
        )).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg("run")
        .arg(directory.path())
        .arg("--json")
        .arg("--trace-out")
        .arg(&trace)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{:?}", output);
    let traces: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&trace).unwrap()).unwrap();
    assert_eq!(traces.len(), 2);
    assert_eq!(traces[0]["summary"]["outcome"], "failed");
    assert_eq!(
        traces[0]["summary"]["first_failure"]["category"],
        "condition_failed"
    );
    assert_eq!(traces[1]["summary"]["outcome"], "succeeded");
}

#[test]
fn missing_runtime_input_allows_retry_with_the_same_trace_path() {
    for suite in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let trace = directory.path().join("run.json");
        if suite {
            std::fs::write(directory.path().join("a.flow.yml"),
                "schema_version: 2\nflow:\n  name: first\n  steps: [{id: ready, kind: iteration_outcome}]\n").unwrap();
        }
        std::fs::write(directory.path().join("b.flow.yml"),
            "schema_version: 2\nflow:\n  name: second\n  inputs: [{name: required}]\n  steps: [{id: state, kind: iteration_outcome}]\n").unwrap();
        let command = || {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-g"));
            cmd.arg("run")
                .arg(directory.path())
                .arg("--trace-out")
                .arg(&trace);
            cmd
        };
        let file_count = || std::fs::read_dir(directory.path()).unwrap().count();
        let inputs = file_count();
        let missing = command().output().unwrap();
        assert_eq!(missing.status.code(), Some(2), "{missing:?}");
        assert!(!trace.exists());
        assert_eq!(file_count(), inputs);
        let retry = command()
            .args(["--input", "required=provided"])
            .output()
            .unwrap();
        assert!(retry.status.success(), "{retry:?}");
        assert_eq!(file_count(), inputs + 1);
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(trace).unwrap()).unwrap();
        if suite {
            assert_eq!(json.as_array().unwrap().len(), 2);
        } else {
            assert_eq!(json["summary"]["outcome"], "succeeded");
        }
    }
}

#[test]
fn saturated_loop_reports_unavailable_waits_without_inventing_zeroes() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("poll.flow.yml");
    std::fs::write(
        &source,
        r#"
schema_version: 2
flow:
  name: saturated
  steps:
    - id: poll
      kind: repeat_until
      max_iterations: 70
      interval_ms: 1
      timeout_ms: 10000
      until: {eq: [{literal: false}, {literal: true}]}
      steps: [{id: state, kind: iteration_outcome}]
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg("run")
        .arg(&source)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("WAIT unavailable (interval 1 ms)"), "{text}");
    assert_eq!(text.matches("    WAIT ").count(), 69);
}
