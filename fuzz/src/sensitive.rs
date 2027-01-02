//! Every input controls only synthetic values and a small set of pure operations.
use common_flow::{FlowEvent, FlowValue, RunOutcome, ValuePathSegment, ValueReference as Expr};
use futures::StreamExt;
use http_flow::protocol::HttpInspector;
use postman_flow::multi::{self, MultiEvent, MultiSession};
use serde_json::json;

mod sql;
#[cfg(test)]
mod tests;

const LIMIT: usize = 512;
const CANARY: &str = "FLOW_Z5_CANARY_9fa27c";
const PUBLIC: &str = "visible_control_604";
const MASK: &str = "[REDACTED]";

fn sanitized(text: &str) {
    assert!(!text.contains(CANARY), "synthetic sensitive value escaped");
}

fn private(value: &FlowValue) {
    assert!(value.is_sensitive(), "derived value lost sensitivity");
    assert_eq!(value.inspection(), MASK);
    assert_eq!(serde_json::to_value(value).unwrap(), MASK);
    sanitized(&format!("{value:?} {:?}", value.value()));
}

fn public(value: &FlowValue) {
    assert!(!value.is_sensitive());
    assert_eq!(value.inspection(), PUBLIC);
    assert_eq!(serde_json::to_value(value).unwrap(), PUBLIC);
    assert!(format!("{value:?}").contains(PUBLIC));
}

fn transformations(secret: &FlowValue, data: &[u8]) {
    // Raw and typed access are intentional positive controls.
    let typed = secret.to_typed_json();
    assert!(typed.to_string().contains(CANARY));
    let decoded = multi::input_value(json!({"typed":typed})).unwrap();
    assert_eq!(&decoded, secret);
    private(&decoded);
    let mut expr = Expr::literal(decoded);
    for b in data.iter().take(6) {
        expr = match b % 5 {
            0 => Expr::array([Expr::literal(PUBLIC), expr]),
            1 => Expr::object([("note", expr), ("label", Expr::literal(PUBLIC))]),
            2 => Expr::get(Expr::array([expr]), [ValuePathSegment::Index(0)], None),
            3 => Expr::coalesce([expr, Expr::literal(PUBLIC)]),
            _ => Expr::merge([
                Expr::object([("item", expr)]),
                Expr::object([("label", Expr::literal(PUBLIC))]),
            ]),
        };
    }
    let derived = expr
        .constant_value()
        .expect("bounded constant transformation");
    private(&derived);
    assert!(derived.to_json().to_string().contains(CANARY));
    let restored = FlowValue::from_typed_json(derived.to_typed_json()).unwrap();
    assert_eq!(derived.is_whole_sensitive(), restored.is_whole_sensitive());
    assert_eq!(derived, restored);
    private(&restored);

    // The surviving text is public, but selecting it depended on a sensitive value.
    let fallback = Expr::get(
        Expr::object([("hidden", expr)]),
        [ValuePathSegment::Key("absent".into())],
        Some(Expr::literal(PUBLIC)),
    )
    .constant_value()
    .unwrap();
    assert_eq!(fallback.to_json(), PUBLIC);
    private(&fallback);
}

fn inspection(secret: &FlowValue) {
    let raw = secret.to_json();
    // A column can contain an embedded echo whose JSON spelling differs
    // from both the original secret and its complete quoted representation.
    let column = json!([format!("prefix-{}-suffix", raw.as_str().unwrap())]);
    let outputs = common_flow::protect_output_aliases(
        [
            ("column".into(), FlowValue::from_json(column.clone())),
            ("label".into(), FlowValue::from(PUBLIC)),
            ("private".into(), secret.clone()),
        ]
        .into(),
    );
    private(&outputs["column"]);
    assert_eq!(outputs["column"].to_json(), column);
    public(&outputs["label"]);

    let mut inspector = HttpInspector::default();
    let snapshot = inspector.inspect_value("value", &raw, true);
    assert_eq!(snapshot.kind(), "redacted");
    sanitized(&format!("{snapshot:?} {inspector:?}"));
    sanitized(&snapshot.json().unwrap());

    // Revisit an already captured event after observing a private binding.
    let mixed = json!({"rows":[{"echo":raw, "label":PUBLIC}]});
    let before = HttpInspector::default().inspect_value("rows", &mixed, false);
    assert!(before.json().unwrap().contains(CANARY));
    let event = inspector.redact_event(http_flow::HttpEvent::RequestPrepared {
        step_id: "read".into(),
        inspection: before,
    });
    sanitized(&format!("{event:?}"));
    let http_flow::HttpEvent::RequestPrepared {
        inspection: value, ..
    } = event
    else {
        unreachable!()
    };
    sanitized(&value.json().unwrap());
    assert_eq!(value.value().unwrap()["rows"][0]["label"], PUBLIC);
    assert_eq!(value.value().unwrap()["rows"][0]["echo"], MASK);
}

// The fixed v2 fixture uses only the kernel's iteration_outcome step.
struct Offline;
impl postman_http::HttpTransport for Offline {
    async fn execute(
        &self,
        _: postman_http::request::Request,
        _: postman_http::request::RequestOptions,
    ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
        panic!("offline fixture requested HTTP")
    }
}

fn output_events(secret: &FlowValue, fail: bool, declared: bool) {
    let mut outputs = vec![
        json!({"name":"first","value":{"concat":[{"literal":"prefix-"},{"input":"item"}]}}),
        json!({"name":"label","value":{"literal":PUBLIC}}),
        json!({"name":"fallback","value":{"get":{"value":{"object":{"row":{"input":"item"}}},"path":["missing"],"default":{"literal":"fallback-alias"}}}}),
        json!({"name":"alias","value":"fallback-alias"}),
    ];
    if fail {
        outputs.push(
            json!({"name":"last","value":{"get":{"value":{"input":"item"},"path":["missing"]}}}),
        );
    }
    let source = json!({"schema_version":2, "flow":{"name":"offline",
        "inputs":[{"name":"item","sensitive":declared}],
        "steps":[{"id":"state","kind":"iteration_outcome"}], "outputs":outputs}});
    let doc = multi::parse_document(&source.to_string()).unwrap();
    assert_eq!(doc.summary().inputs[0].sensitive, declared);
    let plan = doc.compile(&Default::default()).unwrap();
    // Isolate the two sources of sensitivity so one cannot hide loss of the other.
    let input = if declared {
        FlowValue::from_json(secret.to_json())
    } else {
        secret.clone()
    };
    let session = MultiSession {
        inputs: [("item".into(), input)].into(),
        ..Default::default()
    };
    let mut run = multi::execute_document(plan, Offline, session).unwrap();
    let mut finished = false;
    futures::executor::block_on(async {
        while let Some(event) = run.next().await {
            let event = event.unwrap();
            sanitized(&format!("{event:?}"));
            let MultiEvent::Kernel(event) = event else {
                panic!("unexpected HTTP event")
            };
            sanitized(&serde_json::to_string(&event).unwrap());
            if let FlowEvent::FlowFinished { report } = event {
                assert!(!finished);
                finished = true;
                if fail {
                    assert_eq!(report.outcome, RunOutcome::Failed);
                    assert_eq!(report.failures[0].code, "UnavailableOutput");
                    assert_eq!(report.failures[0].message, MASK);
                    assert!(!report.outputs.contains_key("last"));
                } else {
                    assert_eq!(report.outcome, RunOutcome::Succeeded);
                }
                private(&report.outputs["first"]);
                assert!(report.outputs["first"]
                    .to_json()
                    .to_string()
                    .contains(CANARY));
                private(&report.outputs["fallback"]);
                private(&report.outputs["alias"]);
                public(&report.outputs["label"]);
                sanitized(&serde_json::to_string(&report).unwrap());
            }
        }
    });
    assert!(finished);
}

pub fn sensitive_values(data: &[u8]) {
    let Some(text) = super::text(data, LIMIT) else {
        return;
    };
    let (case, payload) = text.split_once('\n').unwrap_or(("", text));
    let secret = FlowValue::from(format!("{CANARY}{payload}")).sensitive();
    private(&secret);
    public(&FlowValue::from(PUBLIC));
    transformations(&secret, payload.as_bytes());
    inspection(&secret);
    let declared = payload.as_bytes().first().is_some_and(|b| b & 1 == 0);
    output_events(&secret, case == "partial" || data.len() % 2 == 1, declared);
    sql::bindings(&secret, case, payload.as_bytes());
}
