// Shared business fixtures and assertions. The library supplies a borrowed transport;
// the CLI supplies a real TCP listener and invokes the installed test binary.
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const API: &str = "api_db_verification";
pub const MONITOR: &str = "binance_price_monitor";
pub const BATCH: &str = "controlled_batch_renewal";
pub const NOW: i64 = 1_740_000_046_123;
pub const TOKEN: &str = "account-secret-canary";
const FIRST: &str = "100.00000000000000000001";
const MAX: &str = "102.000000000000000000011";

pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../postman-flow/examples/multi_domain")
        .join(format!("{name}.flow.yaml"))
}
pub struct Lab {
    pub directory: tempfile::TempDir,
    pub service: Arc<Service>,
    pub config: PathBuf,
}
pub struct Service {
    dir: PathBuf,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    prices: BTreeMap<String, String>,
    bark: Vec<Value>,
    grants: Vec<i64>,
    reject: Option<i64>,
    verified: usize,
}
impl Lab {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("profiles.json");
        let dir = directory.path().to_owned();
        fs::write(&config,json!({"datasources":{
            "accounts":{"dialect":"sqlite","path":"accounts.db"},
            "quotes":{"dialect":"sqlite","path":"quotes.db","write_policy":{"insert":true,"table_allowlist":["prices"]}},
            "roster_db":{"dialect":"sqlite","path":"roster.db","write_policy":{"update":true,"table_allowlist":["roster"]}},
            "service_db":{"dialect":"sqlite","path":"service.db"}
        }}).to_string()).unwrap();
        Self {
            directory,
            config,
            service: Arc::new(Service {
                dir,
                state: Default::default(),
            }),
        }
    }
    pub fn db(&self, name: &str) -> Connection {
        Connection::open(self.directory.path().join(format!("{name}.db"))).unwrap()
    }
    fn roster(&self, ids: &[i64]) {
        let a = self.db("roster");
        a.execute_batch("CREATE TABLE roster(id INTEGER PRIMARY KEY,status TEXT NOT NULL,grant_id INTEGER,failure_code TEXT,failure_reason TEXT)").unwrap();
        let b = self.db("service");
        b.execute_batch("CREATE TABLE entities(id INTEGER PRIMARY KEY); CREATE TABLE grants(id INTEGER PRIMARY KEY, entity_id INTEGER UNIQUE)").unwrap();
        for id in ids {
            a.execute("INSERT INTO roster(id,status) VALUES(?,'pending')", [id])
                .unwrap();
            b.execute("INSERT INTO entities VALUES(?)", [id]).unwrap();
        }
    }
}
impl Service {
    pub fn respond(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: &[u8],
    ) -> (u16, Value) {
        let mut state = self.state.lock().unwrap();
        let body: Value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(body).unwrap()
        };
        match (method, path) {
            ("POST", "/accounts") => {
                let db = Connection::open(self.dir.join("accounts.db")).unwrap();
                db.execute(
                    "INSERT INTO accounts(name,state) VALUES(?,'active')",
                    [body["name"].as_str().unwrap()],
                )
                .unwrap();
                (201, json!({"id":db.last_insert_rowid(),"token":TOKEN}))
            }
            ("POST", "/verify") => {
                assert_eq!(body, json!({"id":1,"name":"Ada","state":"active"}));
                assert!(headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("authorization")
                        && v == &format!("Bearer {TOKEN}")));
                state.verified += 1;
                (200, json!({"verified":true}))
            }
            ("GET", path) if path.starts_with("/api/v3/ticker/price?symbol=") => {
                let symbol = path
                    .split_once('=')
                    .unwrap()
                    .1
                    .strip_suffix("USDT")
                    .unwrap();
                (200, json!({"symbol":symbol,"price":state.prices[symbol]}))
            }
            ("POST", "/bark") => {
                state.bark.push(body);
                (200, json!({"code":200}))
            }
            ("POST", "/grants") => {
                let item = body["entity_id"].as_i64().unwrap();
                state.grants.push(item);
                if state.reject == Some(item) {
                    return (503, json!({"token":TOKEN}));
                }
                let db = Connection::open(self.dir.join("service.db")).unwrap();
                db.execute(
                    "INSERT INTO grants(id,entity_id) VALUES(?,?)",
                    params![item + 100, item],
                )
                .unwrap();
                (201, json!({"id":item+100}))
            }
            other => panic!("unexpected mock operation {other:?}"),
        }
    }
}

pub struct InProcess<'a>(pub &'a Service);
impl postman_http::HttpTransport for InProcess<'_> {
    async fn execute(
        &self,
        request: postman_http::request::Request,
        _: postman_http::request::RequestOptions,
    ) -> Result<postman_http::HttpResponse, postman_http::HttpError> {
        let path = request
            .url
            .strip_prefix("http://local.test")
            .expect("local mock URL");
        let (code, body) = self.0.respond(
            &request.method.to_string(),
            path,
            &request.headers,
            request.body.as_text().unwrap_or_default().as_bytes(),
        );
        Ok(postman_http::HttpResponse::new(
            code,
            vec![],
            body.to_string(),
        ))
    }
}

/// Each runner returns the safe per-file projection. Assertions also observe actual durable state.
pub fn api_db(run: impl Fn(&Lab, &str) -> Value) {
    let lab = Lab::new();
    lab.db("accounts")
        .execute_batch("CREATE TABLE accounts(id INTEGER PRIMARY KEY,name TEXT,state TEXT)")
        .unwrap();
    let report = run(&lab, API);
    assert_eq!(report["outcome"], "succeeded", "{report}");
    assert_eq!(
        report["outputs"],
        json!({"id":1,"customer":"Ada","state":"active","token":"[REDACTED]"})
    );
    assert_eq!(report["redacted_outputs"], json!(["token"]));
    assert_eq!(lab.service.state.lock().unwrap().verified, 1);
}

pub fn monitor(run: impl Fn(&Lab, &str) -> Value) {
    let lab = Lab::new();
    let db = lab.db("quotes");
    db.execute_batch("CREATE TABLE prices(symbol TEXT,minute_bucket INTEGER,price TEXT NOT NULL,PRIMARY KEY(symbol,minute_bucket))").unwrap();
    let minute = NOW / 60000;
    for (offset, price) in [
        (-15, "99999.99"),
        (-14, MAX),
        (-1, "102.000000000000000000010"),
        (1, "999999"),
    ] {
        db.execute(
            "INSERT INTO prices VALUES('BTC',?,?)",
            params![minute + offset, price],
        )
        .unwrap();
    }
    let prices = [
        ("ETH", "11.123456789012345678901"),
        ("BNB", "1.9876543210987654321"),
        ("UNI", "9.99"),
        ("BTC", FIRST),
    ];
    lab.service.state.lock().unwrap().prices = prices
        .iter()
        .map(|(s, p)| (s.to_string(), p.to_string()))
        .collect();
    let first = run(&lab, MONITOR);
    assert_eq!(first["outcome"], "succeeded", "{first}");
    assert_eq!(first["outputs"]["run_at_ms"], NOW);
    assert_eq!(first["outputs"]["minute_bucket"], minute);
    assert_eq!(
        first["outputs"]["btc_maxima"][0],
        json!({"$flow":"decimal","value":MAX})
    );
    let skipped = first["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["step_id"] == "bark" && s["status"] == "skipped")
        .count();
    assert_eq!(skipped, 4);
    assert!(lab.service.state.lock().unwrap().bark.is_empty());
    {
        let mut state = lab.service.state.lock().unwrap();
        for v in state.prices.values_mut() {
            *v = "99.94000000000000000001".into();
        }
    }
    let second = run(&lab, MONITOR);
    assert_eq!(second["outcome"], "succeeded", "{second}");
    let state = lab.service.state.lock().unwrap();
    assert_eq!(state.bark.len(), 1);
    let message = state.bark[0]["body"].as_str().unwrap();
    for field in ["BTC", "99.94000000000000000001", MAX, "1.0206"] {
        assert!(message.contains(field), "{message}");
    }
    for (symbol, price) in prices {
        let found: (String, String) = db
            .query_row(
                "SELECT price,typeof(price) FROM prices WHERE symbol=? AND minute_bucket=?",
                params![symbol, minute],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(found, (price.into(), "text".into()));
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM prices", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        8
    );
}

pub fn mixed_batch(run: impl Fn(&Lab, &str) -> Value) {
    let lab = Lab::new();
    lab.roster(&[1, 2, 3, 4]);
    lab.db("service")
        .execute("INSERT INTO grants VALUES(101,1)", [])
        .unwrap();
    lab.service.state.lock().unwrap().reject = Some(3);
    let first = run(&lab, BATCH);
    assert_eq!(first["outcome"], "completed_with_errors", "{first}");
    assert_eq!(
        first["outputs"]["counts"],
        json!({"completed":3,"failed":1,"pending":0})
    );
    assert_eq!(first["outputs"]["writes"], json!([1, 1, 1, 1]));
    assert_eq!(first["failures"].as_array().unwrap().len(), 1);
    let f = &first["failures"][0];
    assert_eq!(f["failed_step"], "grant");
    assert_eq!(f["iteration"], json!([{"step_id":"renewals","index":2}]));
    let row: (String, String, String) = lab
        .db("roster")
        .query_row(
            "SELECT status,failure_code,failure_reason FROM roster WHERE id=3",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (
            "failed".into(),
            "HttpCheck".into(),
            f["message"].as_str().unwrap().into()
        )
    );
    assert!(!row.2.contains(TOKEN));
    {
        let mut state = lab.service.state.lock().unwrap();
        assert_eq!(state.grants, [2, 3, 4]); // item 4 ran after the failure
        state.reject = None;
    }
    let retry = run(&lab, BATCH);
    assert_eq!(retry["outcome"], "succeeded", "{retry}");
    assert_eq!(
        retry["outputs"]["counts"],
        json!({"completed":4,"failed":0,"pending":0})
    );
    assert_eq!(run(&lab, BATCH)["outcome"], "succeeded");
    assert_eq!(lab.service.state.lock().unwrap().grants, [2, 3, 4, 3]);
}

pub fn reconcile(run: impl Fn(&Lab, &str) -> Value) {
    let lab = Lab::new();
    lab.roster(&[7]);
    let roster = lab.db("roster");
    roster.execute_batch("CREATE TRIGGER fail_once BEFORE UPDATE ON roster WHEN OLD.id=7 BEGIN SELECT RAISE(ABORT,'injected private driver text'); END").unwrap();
    let first = run(&lab, BATCH);
    assert_eq!(first["outcome"], "completed_with_errors", "{first}");
    assert_eq!(first["failures"][0]["failed_step"], "write_back");
    assert!(!first.to_string().contains("injected private"));
    assert_eq!(
        roster
            .query_row("SELECT status FROM roster WHERE id=7", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "pending"
    );
    assert_eq!(
        lab.db("service")
            .query_row("SELECT id FROM grants WHERE entity_id=7", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        107
    );
    roster.execute_batch("DROP TRIGGER fail_once").unwrap();
    let retry = run(&lab, BATCH);
    assert_eq!(retry["outcome"], "succeeded", "{retry}");
    assert!(retry["steps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["step_id"] == "grant" && s["status"] == "skipped"));
    let row: (String, i64) = roster
        .query_row("SELECT status,grant_id FROM roster WHERE id=7", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(row, ("completed".into(), 107));
    assert_eq!(lab.service.state.lock().unwrap().grants, [7]);
}
