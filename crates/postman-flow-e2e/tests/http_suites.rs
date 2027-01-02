use std::{collections::BTreeMap, fs, path::Path, sync::Mutex};

use postman_cli::{prepare_flow, run_flow, RunReport};
use postman_flow::{
    files::{classify_file, FileKind, FileLoader},
    kernel::LoopFinishReason,
    multi::CompileOptions,
    DomainSet,
};
use postman_http::{
    request::{HttpMethod, Request, RequestBody, RequestOptions},
    HttpError, HttpResponse, HttpTransport,
};
use serde_json::{json, Value};

#[test]
fn all_http_suites_and_release_fixtures_compile_as_v2() {
    let options = CompileOptions {
        domains: DomainSet::HTTP,
        ..Default::default()
    };
    for (directory, expected) in [
        ("suites/vaultwarden/flows", 15),
        ("suites/meilisearch/flows", 7),
        ("suites/qdrant/flows", 3),
        ("../../tests/fixtures/flows/v2", 2),
    ] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory);
        let loader = FileLoader::new(&root).unwrap();
        let mut count = 0;
        for entry in fs::read_dir(&root).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if classify_file(&path) != Some(FileKind::Flow) {
                continue;
            }
            let merged = loader.load(entry.file_name().to_str().unwrap()).unwrap();
            let plan = prepare_flow(&merged.yaml, &path, &options).unwrap();
            assert_eq!(plan.schema_version(), 2, "{}", path.display());
            count += 1;
        }
        assert_eq!(count, expected, "{directory}");
    }
}

struct Script<'a> {
    requests: &'a Mutex<Vec<Request>>,
    responses: &'a [(u16, Value)],
}

impl HttpTransport for Script<'_> {
    async fn execute(
        &self,
        request: Request,
        _: RequestOptions,
    ) -> Result<HttpResponse, HttpError> {
        let mut requests = self.requests.lock().unwrap();
        let (status, body) = &self.responses[requests.len()];
        requests.push(request);
        Ok(HttpResponse::new(*status, vec![], body.to_string()))
    }
}

async fn replay(
    source: &str,
    inputs: BTreeMap<String, String>,
    responses: &[(u16, Value)],
) -> (RunReport, Vec<Request>) {
    let requests = Mutex::new(Vec::new());
    let report = run_flow(
        Script {
            requests: &requests,
            responses,
        },
        Path::new("suite.http.yml"),
        source,
        &inputs,
        RequestOptions::default(),
    )
    .await
    .unwrap();
    assert!(report.success, "{report:#?}");
    let requests = requests.into_inner().unwrap();
    assert_eq!(requests.len(), responses.len());
    (report, requests)
}

#[tokio::test]
async fn vaultwarden_uses_the_token_on_the_wire_and_redacts_the_report() {
    // Expose the step export under a neutral name to test sensitivity propagation.
    let login = concat!(
        include_str!("../suites/vaultwarden/flows/login.http.yml"),
        "  outputs: [{name: result, value: {step: step-3-login-success, output: auth_token}}]\n"
    );
    let (report, requests) = replay(
        login,
        BTreeMap::new(),
        &[
            (200, json!({"kdf": 0})),
            (200, json!({})),
            (200, json!({"token_type": "Bearer", "access_token": "login-canary"})),
            (200, json!({"email": "user1@example.com"})),
            (400, json!({"object": "error", "message": "Username or password is incorrect. Try again"})),
        ],
    )
    .await;
    assert_eq!(
        requests[2].headers,
        [
            (
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into()
            ),
            ("Bitwarden-Client-Version".into(), "2024.1.0".into()),
        ]
    );
    assert!(
        matches!(&requests[2].body, RequestBody::UrlEncoded(form) if form.contains("username=user1%40example.com&password="))
    );
    assert_eq!(
        requests[3].headers,
        [("Authorization".into(), "Bearer login-canary".into())]
    );
    assert_eq!(report.outputs["result"], "[REDACTED]");
    assert_eq!(report.redacted_outputs, ["result"]);
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("login-canary"));
}

#[tokio::test]
async fn qdrant_vectors_prices_and_filters_remain_json_numbers() {
    let berlin = json!({"id": 1, "payload": {"city": "Berlin"}});
    let london = json!({"id": 2, "payload": {"city": "London"}});
    let tokyo = json!({"id": 4, "payload": {"city": "Tokyo"}});
    let (_, requests) = replay(
        include_str!("../suites/qdrant/flows/points_and_vector_search.http.yml"),
        BTreeMap::new(),
        &[
            (200, json!({"status":"ok","result":{"status":"completed"}})),
            (200, json!({"status":"ok","result":{"count":4}})),
            (200, json!({"status":"ok","result":{"points":[tokyo]}})),
            (200, json!({"status":"ok","result":{"points":[london]}})),
            (200, json!({"status":"ok","result":{"points":[berlin]}})),
            (
                200,
                json!({"status":"ok","result":{"points":[berlin,london]}}),
            ),
        ],
    )
    .await;
    assert_eq!(
        requests[1].body,
        RequestBody::Raw("{\n  \"exact\": true\n}\n".into())
    );
    let body = |index: usize| {
        let RequestBody::Raw(raw) = &requests[index].body else {
            panic!("expected raw JSON");
        };
        serde_json::from_str::<Value>(raw).unwrap()
    };
    let first = &body(0)["points"][0];
    assert_eq!(first["id"], 1);
    assert_eq!(first["vector"], json!([0.05, 0.61, 0.76, 0.74]));
    assert_eq!(first["payload"]["price"], 1.99);
    let query = body(4);
    assert_eq!(query["limit"], 2);
    assert_eq!(query["filter"]["must"][0]["range"]["lte"], 5.0);
}

#[tokio::test]
async fn meilisearch_streams_the_selected_file_and_polls_each_task_with_the_master_key() {
    let (report, requests) = replay(
        include_str!("../suites/meilisearch/flows/hackernews_streaming.http.yml"),
        BTreeMap::from([
            ("master_key".into(), "master-canary".into()),
            ("dataset_path".into(), "selected data.ndjson".into()),
        ]),
        &[
            (202, json!({"taskUid": 71})),
            (200, json!({"status":"succeeded"})),
            (202, json!({"taskUid": 72, "status":"enqueued"})),
            (200, json!({"status":"succeeded"})),
            (
                202,
                json!({"taskUid": 73, "status":"enqueued", "type":"documentAdditionOrUpdate"}),
            ),
            (200, json!({"status":"processing"})),
            (200, json!({"status":"succeeded"})),
            (202, json!({"taskUid": 74, "status":"enqueued"})),
            (200, json!({"status":"succeeded"})),
        ],
    )
    .await;
    assert_eq!(requests[4].method, HttpMethod::POST);
    assert_eq!(
        requests[4].url,
        "http://127.0.0.1:7700/indexes/hackernews/documents"
    );
    assert_eq!(
        requests[4].body,
        RequestBody::File("selected data.ndjson".into())
    );
    let authorization = ("Authorization".into(), "Bearer master-canary".into());
    assert_eq!(
        requests[4].headers,
        [
            ("Content-Type".into(), "application/x-ndjson".into()),
            authorization.clone()
        ]
    );
    for (index, task) in [(1, 71), (3, 72), (5, 73), (6, 73), (8, 74)] {
        assert_eq!(requests[index].method, HttpMethod::GET);
        assert_eq!(
            requests[index].url,
            format!("http://127.0.0.1:7700/tasks/{task}")
        );
        assert_eq!(
            requests[index].headers,
            std::slice::from_ref(&authorization)
        );
    }
    assert_eq!(report.loops.len(), 4);
    assert_eq!(report.loops[2].total_executed, 2);
    assert_eq!(report.loops[2].iterations[0].wait_interval_ms, Some(100));
    assert!(report
        .loops
        .iter()
        .all(|task| task.limit == 3000 && task.reason == Some(LoopFinishReason::ConditionMet)));
    assert!(!serde_json::to_string(&report)
        .unwrap()
        .contains("master-canary"));
}
