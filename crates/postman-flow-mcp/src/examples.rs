use super::*;

struct Example {
    name: &'static str,
    description: &'static str,
    domains: DomainSet,
    yaml: &'static str,
}

const EXAMPLES:&[Example]=&[
    Example{name:"minimal",description:"Extract and reuse an HTTP response value",domains:DomainSet::HTTP,yaml:include_str!("../../postman-flow/examples/flows/httpbingo_minimal.http.yml")},
    Example{name:"api_catalog",description:"Declare and call reusable v1 API definitions",domains:DomainSet::HTTP,yaml:include_str!("../../postman-flow/examples/flows/httpbingo_catalog.http.yml")},
    Example{name:"bounded_loops",description:"Iterate over a collection and poll an endpoint",domains:DomainSet::HTTP,yaml:include_str!("../../postman-flow/examples/flows/httpbingo_loops.http.yml")},
    Example{name:"http_status",description:"Check an HTTP response in v2",domains:DomainSet::HTTP,yaml:"schema_version: 2\nflow: {name: Status, steps: [{id: check, kind: http, method: GET, url: 'https://example.org', checks: [{kind: status, equals: 200}]}]}"},
    Example{name:"sql_scalar",description:"Read a scalar from a named SQLite profile",domains:DomainSet::SQL,yaml:"schema_version: 2\ndatasources: {db: {dialect: sqlite}}\nflow: {name: Scalar, steps: [{id: read, kind: sql, datasource: db, dialect: sqlite, sql: SELECT 1}], outputs: [{name: value, value: {step: read, output: scalar}}]}"},
    Example{name:"iteration_outcome",description:"Inspect kernel iteration state",domains:DomainSet::NONE,yaml:"schema_version: 2\nflow: {name: Outcome, steps: [{id: state, kind: iteration_outcome}]}"},
    Example{name:"api_db_verification",description:"Verify an HTTP registration against persisted account data",domains:DomainSet::ALL,yaml:include_str!("../../postman-flow/examples/multi_domain/api_db_verification.flow.yaml")},
    Example{name:"binance_price_monitor",description:"Record spot prices and conditionally notify over HTTP",domains:DomainSet::ALL,yaml:include_str!("../../postman-flow/examples/multi_domain/binance_price_monitor.flow.yaml")},
    Example{name:"controlled_batch_renewal",description:"Renew grants and record per-item outcomes",domains:DomainSet::ALL,yaml:include_str!("../../postman-flow/examples/multi_domain/controlled_batch_renewal.flow.yaml")},
];

pub(super) fn list(server: &FlowMcpServer) -> Result<ExamplesOutput, String> {
    let mut examples = Vec::new();
    for e in EXAMPLES
        .iter()
        .filter(|e| server.options.domains.contains(e.domains))
    {
        let doc = multi::parse_document(e.yaml).map_err(|p| details(&p))?;
        let yaml = multi::write_document_yaml(&doc).map_err(|p| details(&p))?;
        let flow_name = doc.summary().name;
        // A restricted static catalog or step budget may exclude a bundled example.
        if doc.compile(&server.options).is_err() {
            continue;
        }
        examples.push(FlowExample {
            name: e.name.into(),
            description: e.description.into(),
            flow_name,
            document: yaml_serde::from_str(&yaml).map_err(|_| "invalid bundled example")?,
        });
    }
    Ok(ExamplesOutput { examples })
}
