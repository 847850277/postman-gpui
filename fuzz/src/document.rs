use http_flow::DocumentErrorCode;
use jsonschema::Validator;
use postman_flow::{
    multi::{self, CompileOptions, CompiledFlow, Document, DomainSet, FlowProblem},
    FLOW_DOCUMENT_SCHEMA_JSON, VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON,
};
use serde_json::Value;
use std::sync::LazyLock;

// Include the first byte past the production parser's 2 MiB limit.
const LIMIT: usize = 2 * 1024 * 1024;
const DOMAINS: [DomainSet; 4] = [
    DomainSet::ALL,
    DomainSet::HTTP,
    DomainSet::SQL,
    DomainSet::NONE,
];

fn validator(schema: Value) -> Validator {
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&schema)
        .expect("built-in schema")
}

// Only trusted, self-contained schemas. jsonschema's file and HTTP resolvers
// are disabled in the fuzz workspace.
static EDITOR: LazyLock<Validator> =
    LazyLock::new(|| validator(serde_json::from_str(VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON).unwrap()));
static V1: LazyLock<Validator> =
    LazyLock::new(|| validator(serde_json::from_str(FLOW_DOCUMENT_SCHEMA_JSON).unwrap()));
static V2: LazyLock<[Validator; 4]> =
    LazyLock::new(|| DOMAINS.map(|domains| validator(multi::multi_flow_schema_json(domains))));

fn canonical_wire(canonical: &str) -> Value {
    // Direct Value deserialization can interpret a user-defined map key as
    // serde_json's private RawValue marker. Keep YAML keys as data.
    let yaml: yaml_serde::Value = yaml_serde::from_str(canonical).expect("canonical YAML");
    serde_json::to_value(yaml).expect("canonical YAML is JSON-compatible")
}

fn schema_acceptance(version: u64, wire: &Value) -> [bool; 4] {
    assert_eq!(wire["schema_version"], version);
    let valid = match version {
        1 => {
            let http = V1.is_valid(wire);
            DOMAINS.map(|domains| domains.http && http)
        }
        2 => V2.each_ref().map(|schema| schema.is_valid(wire)),
        _ => unreachable!("unsupported document version"),
    };
    // The checked-in editor schema is the union of HTTP v1 and all-domain v2.
    // Canonical max_items already fits usize, including on 32-bit targets.
    assert_eq!(EDITOR.is_valid(wire), valid[0]);
    valid
}

fn compare_plans(a: &CompiledFlow, b: &CompiledFlow) {
    assert_eq!(a.name(), b.name());
    assert_eq!(a.step_count(), b.step_count());
    assert_eq!(a.steps().len(), b.steps().len());
    for (id, left) in a.steps() {
        let right = &b.steps()[id];
        assert_eq!(left.name, right.name);
        assert_eq!(left.kind, right.kind);
        assert_eq!(left.limit, right.limit);
    }
    match (a.typed_plan(), b.typed_plan()) {
        (Some(a), Some(b)) => {
            assert_eq!(a.inputs(), b.inputs());
            assert!(a.outputs().eq(b.outputs()));
        }
        (None, None) => {}
        _ => panic!("round-trip changed plan version"),
    }
}

fn expected_write_error(error: &FlowProblem) -> bool {
    match error {
        FlowProblem::Document(d) => matches!(
            d.code.as_str(),
            "DocumentTooLarge" | "NestingLimit" | "Serialization"
        ),
        FlowProblem::LegacyDocument(d) => matches!(
            d.code,
            DocumentErrorCode::LimitExceeded | DocumentErrorCode::Serialization
        ),
        _ => false,
    }
}

fn round_trip(source: &str) -> Result<([bool; 4], [bool; 4]), FlowProblem> {
    let (version, parsed) = multi::parse_versioned_document(source);
    let before = parsed?;
    assert_eq!(version, Some(before.schema_version()));

    // compile takes ownership. Keep the draft available to the writer even
    // when its references, types or SQL policy will fail semantic validation.
    let canonical = match multi::write_document_yaml(&before) {
        Ok(yaml) => yaml,
        Err(error) => {
            let _ = before.compile(&CompileOptions::default());
            assert!(
                expected_write_error(&error),
                "unexpected writer error {error:?}"
            );
            return Err(error);
        }
    };
    let (saved_version, parsed) = multi::parse_versioned_document(&canonical);
    assert_eq!(version, saved_version);
    let after = parsed.expect("successfully written YAML must parse");
    assert_eq!(before.summary(), after.summary());
    match (&before, &after) {
        (Document::V1(a), Document::V1(b)) => assert_eq!(a, b),
        (Document::V2(a), Document::V2(b)) => {
            // Includes typed defaults, expressions, nested step order and layout.
            assert_eq!(
                serde_json::to_value(a).unwrap(),
                serde_json::to_value(b).unwrap()
            );
        }
        _ => panic!("round-trip changed document version"),
    }

    // Decode only bounded, re-parsed canonical YAML with the secondary reader.
    let valid = schema_acceptance(before.schema_version(), &canonical_wire(&canonical));
    let supported = match &before {
        // The v1 schema checks the entire catalog, while the compiler only
        // visits referenced APIs. Its only domain requirement is HTTP.
        Document::V1(_) => DOMAINS.map(|domains| domains.http),
        Document::V2(_) => valid,
    };

    // Reuse the first pair and re-parse for the remaining selections because
    // Document::compile consumes its input. No plan is executed.
    let mut first = Some((before, after));
    let compiled = DOMAINS.map(|domains| {
        let options = CompileOptions {
            domains,
            ..Default::default()
        };
        let (a, b) = first.take().unwrap_or_else(|| {
            (
                multi::parse_document(source).unwrap(),
                multi::parse_document(&canonical).unwrap(),
            )
        });
        match (a.compile(&options), b.compile(&options)) {
            (Ok(a), Ok(b)) => {
                compare_plans(&a, &b);
                true
            }
            (Err(_), Err(_)) => false,
            _ => panic!("round-trip changed compilation for {domains:?}"),
        }
    });
    // A structurally valid draft can still fail semantic compilation.
    for (index, domains) in DOMAINS.iter().enumerate() {
        assert_eq!(
            compiled[index],
            compiled[0] && supported[index],
            "{domains:?}"
        );
    }
    Ok((valid, compiled))
}

pub fn versioned_document(data: &[u8]) {
    if let Some(source) = super::text(data, LIMIT + 1) {
        let _ = round_trip(source);
    }
}

#[cfg(test)]
mod tests;
