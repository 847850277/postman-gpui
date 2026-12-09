use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn explicit_conversion_reports_are_lossless_and_redact_both_encoding_modes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("encoding.flow.yml");
    fs::write(
        &file,
        include_str!("../../postman-flow/tests/fixtures/encoding.flow.yml"),
    )
    .unwrap();
    for fail in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_postman-g"));
        cmd.arg("run").arg(&file).arg("--json");
        if fail {
            cmd.args(["--input", "id=synthetic-conversion-input"]);
        }
        let output = cmd.output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(i32::from(fail)), "{text}");
        for raw in [
            "synthetic value",
            "synthetic%20value",
            "synthetic+value",
            "synthetic-conversion-input",
        ] {
            assert!(!text.contains(raw));
        }
        let suite: Value = serde_json::from_str(&text).unwrap();
        let report = &suite["files"][0]["report"];
        if fail {
            assert_eq!(report["failures"][0]["code"], "AssertionEvaluation");
        } else {
            assert_eq!(report["outputs"]["id"], "9007199254740993");
            assert_eq!(
                report["outputs"]["decimal"],
                json!({"$flow":"decimal","value":"9007199254740993"})
            );
            assert_eq!(report["outputs"]["component"], "[REDACTED]");
            assert_eq!(report["outputs"]["form"], "[REDACTED]");
        }
    }
}

#[test]
fn binary_sends_structured_encoding_bytes_and_one_content_type() {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!(
        "http://{}/echo?raw=%2f#fragment",
        listener.local_addr().unwrap()
    );
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let (stream, _) = loop {
            match listener.accept() {
                Ok(s) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "missing request");
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("{e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut headers = vec![];
        let mut length = 0;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            let (k, v) = line.trim().split_once(':').unwrap();
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse::<usize>().unwrap();
            }
            headers.push((k.to_owned(), v.trim().to_owned()));
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        write!(
            reader.into_inner(),
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .unwrap();
        (first, headers, String::from_utf8(body).unwrap())
    });
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("request.flow.yml");
    let raw = "synthetic +%&=/é";
    let doc = json!({"schema_version":2,"flow":{"name":"Encoded request","inputs":[{"name":"credential","default":raw,"sensitive":true}],"steps":[{"kind":"http","id":"send","method":"POST","url":url,"query":[{"name":"q","value":{"input":"credential"}},{"name":"q","value":""}],"body":{"kind":"url_encoded","fields":[{"name":"v","value":{"input":"credential"}}]}}]}});
    fs::write(&file, doc.to_string()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_postman-g"))
        .arg("run")
        .arg(file)
        .arg("--json")
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .unwrap();
    let (first, headers, body) = server.join().unwrap();
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(result.status.success(), "{output}");
    assert_eq!(
        first,
        "POST /echo?raw=%2f&q=synthetic%20%2B%25%26%3D%2F%C3%A9&q= HTTP/1.1\r\n"
    );
    assert_eq!(body, "v=synthetic+%2B%25%26%3D%2F%C3%A9");
    assert_eq!(
        headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .count(),
        1
    );
    for value in [raw, "synthetic%20", "synthetic+%2B"] {
        assert!(!output.contains(value));
    }
}
