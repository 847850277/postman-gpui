use super::{Definition, Source};

// These nine IDs, their order and their descriptions are part of the original
// no-argument list_flow_examples response.
pub(super) const ORIGINAL: &[Definition] = &[
    Definition {
        id: "minimal",
        description: "Extract and reuse an HTTP response value",
        features: &["http", "jsonpath"],
        setup: &[],
        topics: &["references", "scope", "assertions"],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/flows/httpbingo_minimal.http.yml"
        )),
    },
    Definition {
        id: "api_catalog",
        description: "Declare and call reusable v1 API definitions",
        features: &["http", "api", "json"],
        setup: &[],
        topics: &["api_bindings", "scope", "references", "assertions"],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/flows/httpbingo_catalog.http.yml"
        )),
    },
    Definition {
        id: "bounded_loops",
        description: "Iterate over a collection and poll an endpoint",
        features: &["for_each", "repeat_until", "collect"],
        setup: &[],
        topics: &["loop_exports", "scope", "references", "assertions"],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/flows/httpbingo_loops.http.yml"
        )),
    },
    Definition {
        id: "http_status",
        description: "Check an HTTP response in v2",
        features: &["http", "status"],
        setup: &[],
        topics: &["assertions"],
        source: Source::Yaml(
            "schema_version: 2
flow:
  name: Status
  steps:
    - id: check
      kind: http
      method: GET
      url: https://example.org
      checks: [{kind: status, equals: 200}]",
        ),
    },
    Definition {
        id: "sql_scalar",
        description: "Read a scalar from a named SQLite profile",
        features: &["sqlite", "scalar"],
        setup: &[],
        topics: &["references", "scope"],
        source: Source::Yaml(
            "schema_version: 2
datasources: {db: {dialect: sqlite}}
flow:
  name: Scalar
  steps: [{id: read, kind: sql, datasource: db, dialect: sqlite, sql: SELECT 1}]
  outputs: [{name: value, value: {step: read, output: scalar}}]",
        ),
    },
    Definition {
        id: "iteration_outcome",
        description: "Inspect kernel iteration state",
        features: &["kernel", "iteration_outcome"],
        setup: &[],
        topics: &["iteration_outcome"],
        source: Source::Yaml(
            "schema_version: 2
flow: {name: Outcome, steps: [{id: state, kind: iteration_outcome}]}",
        ),
    },
    Definition {
        id: "api_db_verification",
        description: "Verify an HTTP registration against persisted account data",
        features: &["sqlite", "api", "jsonpath"],
        setup: &["service_fixture", "provision_tables"],
        topics: &[
            "api_bindings",
            "references",
            "scope",
            "sql_parameters",
            "assertions",
        ],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/multi_domain/api_db_verification.flow.yaml"
        )),
    },
    Definition {
        id: "binance_price_monitor",
        description: "Record spot prices and conditionally notify over HTTP",
        features: &["sqlite", "insert", "for_each", "decimal"],
        setup: &["provision_tables"],
        topics: &[
            "calc",
            "loop_exports",
            "sql_parameters",
            "assertions",
            "references",
        ],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/multi_domain/binance_price_monitor.flow.yaml"
        )),
    },
    Definition {
        id: "controlled_batch_renewal",
        description: "Renew grants and record per-item outcomes",
        features: &["sqlite", "update", "for_each"],
        setup: &["service_fixture", "provision_tables"],
        topics: &[
            "iteration_outcome",
            "loop_exports",
            "sql_parameters",
            "assertions",
            "scope",
            "references",
        ],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/multi_domain/controlled_batch_renewal.flow.yaml"
        )),
    },
];

pub(super) const ADDITIONAL: &[Definition] = &[
    Definition {
        id: "json_get",
        description: "Read nested cart fields with optional defaults",
        features: &["json", "cart"],
        setup: &["service_fixture"],
        topics: &["get", "api_bindings", "references", "scope"],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/multi_domain/json_get.flow.yaml"
        )),
    },
    Definition {
        id: "json_merge",
        description: "Override order defaults with shallow object merges",
        features: &["json", "order"],
        setup: &["service_fixture"],
        topics: &["merge", "get", "api_bindings", "references"],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/multi_domain/json_merge.flow.yaml"
        )),
    },
    Definition {
        id: "json_transform",
        description: "Filter a cart and map selected items into an order",
        features: &["json", "cart", "array", "filter", "map"],
        setup: &["service_fixture"],
        topics: &["filter", "map", "get", "merge", "scope", "api_bindings"],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/multi_domain/json_transform.flow.yaml"
        )),
    },
    Definition {
        id: "sqlite_code",
        description: "Bind code as a string to preserve leading zeros such as 00123 in SQLite",
        features: &["sqlite", "text", "leading_zeros"],
        setup: &[],
        topics: &["sql_parameters", "assertions", "references"],
        source: Source::Yaml(include_str!(
            "../../../postman-flow/examples/multi_domain/sqlite_code.flow.yaml"
        )),
    },
    Definition {
        id: "includes",
        description: "Compose nested fragments and reuse steps with a prefix",
        features: &["kernel", "prefix", "multi_file"],
        setup: &[],
        topics: &["includes", "references", "iteration_outcome"],
        source: Source::Split {
            entry: "entry.flow.yml",
            files: &[
                (
                    "entry.flow.yml",
                    include_str!("../../../postman-flow/examples/includes/entry.flow.yml"),
                ),
                (
                    "common.yml",
                    include_str!("../../../postman-flow/examples/includes/common.yml"),
                ),
                (
                    "a.yml",
                    include_str!("../../../postman-flow/examples/includes/a.yml"),
                ),
                (
                    "b.yml",
                    include_str!("../../../postman-flow/examples/includes/b.yml"),
                ),
                (
                    "steps.yml",
                    include_str!("../../../postman-flow/examples/includes/steps.yml"),
                ),
            ],
        },
    },
];
