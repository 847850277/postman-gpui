use super::DomainSet;
use serde_json::{json, Map, Value};

fn reference(name: &str) -> Value {
    json!({"$ref":format!("#/$defs/{name}")})
}
fn array(items: Value) -> Value {
    json!({"type":"array","items":items})
}
fn map(items: Value) -> Value {
    json!({"type":"object","additionalProperties":items})
}
fn record(required: &[&str], properties: Value) -> Value {
    json!({"type":"object","additionalProperties":false,"required":required,"properties":properties})
}
fn variant(name: &str, schema: Value) -> Value {
    record(&[name], json!({name:schema}))
}
fn step(kind: &str, mut body: Value) -> Value {
    let props = body["properties"].as_object_mut().expect("object schema");
    props.insert("id".into(), reference("name"));
    props.insert("kind".into(), json!({"const":kind}));
    props.insert("name".into(), json!({"type":"string"}));
    props.insert("when".into(), reference("condition"));
    body["required"]
        .as_array_mut()
        .unwrap()
        .extend([json!("id"), json!("kind")]);
    body
}

/// Assemble a self-contained Draft 2020-12 schema for the selected, compiled-in domains.
pub fn multi_flow_schema_json(_domains: DomainSet) -> Value {
    let expr = reference("expr");
    let name = reference("name");
    let steps = array(reference("step"));
    let count = json!({"type":"integer","minimum":1,"maximum":10000});
    let direct = record(&["step", "output"], json!({"step":name,"output":name}));
    let named = record(&["step", "name"], json!({"step":name,"name":name}));
    let mut defs = Map::new();
    defs.insert(
        "name".into(),
        json!({"type":"string","minLength":1,"pattern":"\\S"}),
    );
    defs.insert("stepRef".into(), json!({"oneOf":[named,direct]}));
    let typed = record(
        &["sensitive", "value"],
        json!({
            "sensitive": { "type": "boolean" },
            "value": { "type": "object", "required": ["type"] },
            "legacy_sensitive": { "type": "boolean" },
            "legacy_number": { "type": "number" },
            "legacy_key_order": array(json!({"type": "string"})),
        }),
    );
    let expressions = [
        json!({"type": "string"}),
        reference("stepRef"),
        variant("input", name.clone()),
        variant("output", reference("stepRef")),
        variant("literal", json!(true)),
        variant("typed", typed),
        variant("iteration_failures", json!({"const": true})),
        variant("calc", json!({"type": "string"})),
        variant(
            "coalesce",
            json!({"type": "array", "minItems": 1, "items": expr}),
        ),
        variant("concat", array(expr.clone())),
        variant("string", expr.clone()),
        variant("object", map(expr.clone())),
        variant("array", array(expr.clone())),
    ];
    defs.insert("expr".into(), json!({"oneOf": expressions}));
    let mut conditions: Vec<_> = ["eq", "ne", "gt", "gte", "lt", "lte", "in"]
        .into_iter()
        .map(|op| {
            variant(
                op,
                json!({"type":"array","minItems":2,"maxItems":2,"items":expr}),
            )
        })
        .collect();
    conditions.extend([
        variant("and", array(reference("condition"))),
        variant("or", array(reference("condition"))),
        variant("not", reference("condition")),
    ]);
    defs.insert("condition".into(), json!({"oneOf":conditions}));
    let kinds = vec![
        step("iteration_outcome", record(&[], json!({}))),
        step(
            "for_each",
            record(
                &["items", "as", "max_iterations", "steps"],
                json!({
                    "items":expr,"as":name,"index_as":name,"max_iterations":count,"on_error":{"enum":["fail_fast","continue"]},
                    "steps":steps,"exports":array(record(&["name","collect"],json!({"name":name,"collect":reference("stepRef")})))
                }),
            ),
        ),
        step(
            "repeat_until",
            record(
                &[
                    "until",
                    "interval_ms",
                    "timeout_ms",
                    "max_iterations",
                    "steps",
                ],
                json!({
                    "until":reference("condition"),"fail_when":reference("condition"),"steps":steps,"max_iterations":count,
                    "interval_ms":{"type":"integer","minimum":1,"maximum":60000},"timeout_ms":{"type":"integer","minimum":1,"maximum":86400000},
                    "carry":array(record(&["name","initial","from"],json!({"name":name,"initial":expr,"from":reference("stepRef")})))
                }),
            ),
        ),
    ];
    let props = json!({
        "schema_version":{"const":2},
        "editor":record(&[],json!({"nodes":map(record(&["x","y"],json!({"x":{"type":"number"},"y":{"type":"number"}})))})),
        "flow":record(&["name","steps"],json!({
            "name":name,"steps":{"type":"array","minItems":1,"items":reference("step")},
            "inputs":array(record(&["name"],json!({"name":name,"default":true,"sensitive":{"type":"boolean"}}))),
            "outputs":array(record(&["name","value"],json!({"name":name,"value":expr})))
        }))
    });
    #[cfg(any(feature = "http", feature = "sql"))]
    let (mut kinds, mut props) = (kinds, props);
    #[cfg(feature = "http")]
    if _domains.http {
        let v1: Value = serde_json::from_str(http_flow::FLOW_DOCUMENT_SCHEMA_JSON)
            .expect("bundled HTTP schema");
        for id in [
            "api",
            "api_request",
            "header",
            "body",
            "auth",
            "options",
            "check",
            "export",
        ] {
            defs.insert(id.into(), v1["$defs"][id].clone());
        }
        for id in ["text", "json_expression"] {
            defs.insert(id.into(), expr.clone());
        }
        props["apis"] = map(reference("api"));
        for mut shape in [
            defs["api_request"].clone(),
            record(&["api"], json!({"api":name,"bindings":map(expr.clone())})),
        ] {
            shape["properties"]["checks"] = array(reference("check"));
            shape["properties"]["exports"] = array(reference("export"));
            kinds.push(step("http", shape));
        }
    }
    #[cfg(feature = "sql")]
    if _domains.sql {
        let mut sql = sql_flow::sql_step_schema_json();
        let fragment = sql.as_object_mut().unwrap().remove("$defs").unwrap();
        defs.extend(fragment.as_object().unwrap().clone());
        defs.insert("sqlValueRef".into(), expr.clone());
        let dialect = sql["properties"]["dialect"].clone();
        let mode = sql["properties"]["mode"].clone();
        kinds.push(step("sql", sql));
        let transaction = record(
            &["datasource", "dialect", "transaction", "action"],
            json!({
                "datasource": name, "dialect": dialect, "transaction": name,
                "action": {"enum": ["begin", "commit", "rollback"]},
                "isolation": {"enum": ["serializable", "read_committed", "repeatable_read"]},
                "mode": mode, "dry_run": {"type": "boolean"}
            }),
        );
        kinds.push(step("sql_transaction", transaction));
        props["datasources"] = map(record(
            &["dialect"],
            json!({"dialect":dialect,"write_policy":{"type":"object","$ref":"#/$defs/sqlWritePolicy"},"sensitive":{"type":"boolean"}}),
        ));
    }
    defs.insert("step".into(), json!({"oneOf":kinds}));
    let mut schema = record(&["schema_version", "flow"], props);
    schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    schema["$defs"] = Value::Object(defs);
    schema
}
