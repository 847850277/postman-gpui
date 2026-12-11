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
    props.insert("name".into(), reference("name"));
    props.insert("when".into(), reference("condition"));
    body["required"]
        .as_array_mut()
        .unwrap()
        .extend([json!("id"), json!("kind")]);
    body
}

// The lossless integer wire format is a signed decimal *string*. Bound its
// significant digits lexicographically because schema minimum/maximum apply to numbers.
fn int_pattern() -> String {
    let max = i128::MAX.to_string();
    let mut ranges = vec![format!("[0-9]{{1,{}}}", max.len() - 1), max.clone()];
    for (i, digit) in max.bytes().enumerate() {
        if digit > b'0' {
            ranges.push(format!(
                "{}[0-{}][0-9]{{{}}}",
                &max[..i],
                char::from(digit - 1),
                max.len() - i - 1
            ));
        }
    }
    format!(
        "^(?:[+-]?0*(?:{})|-0*{})$",
        ranges.join("|"),
        i128::MIN.unsigned_abs()
    )
}

fn typed_value() -> Value {
    let integer_text = json!({"type":"string","pattern":"^[+-]?[0-9]+$"});
    let typed = reference("typedValue");
    let payload = |kind: &str, value: Value| {
        record(
            &["type", "value"],
            json!({"type":{"const":kind},"value":value}),
        )
    };
    let kinds = [
        record(
            &["type"],
            json!({"type":{"const":"null"},"value":{"type":"null"}}),
        ),
        payload("bool", json!({"type":"boolean"})),
        payload("int", json!({"type":"string","pattern":int_pattern()})),
        payload(
            "decimal",
            record(
                &["coefficient", "scale"],
                json!({"coefficient":integer_text,"scale":{"type":"integer","minimum":i64::MIN,"maximum":i64::MAX}}),
            ),
        ),
        payload("string", json!({"type":"string"})),
        payload(
            "bytes",
            array(json!({"type":"integer","minimum":0,"maximum":255})),
        ),
        payload(
            "timestamp",
            record(
                &["value"],
                json!({"value":{"type":"string","format":"date-time","pattern":r"^\d{4}-\d{2}-\d{2}[Tt ]\d{2}:\d{2}:\d{2}(\.\d+)?([Zz]|[+-]\d{2}:\d{2})$"},"timezone":{"type":["string","null"]}}),
            ),
        ),
        payload("array", array(typed.clone())),
        payload("object", map(typed)),
    ];
    let mut schema = record(
        &["sensitive", "value"],
        json!({
            "value":{"oneOf":kinds},"sensitive":{"type":"boolean"},
            "legacy_sensitive":{"type":["boolean","null"]},"legacy_number":{"type":["number","null"]},
            "legacy_key_order":{"type":["array","null"],"items":{"type":"string"},"uniqueItems":true}
        }),
    );
    let constraints = [
        ("legacy_number", "number", json!(["int", "decimal"])),
        ("legacy_key_order", "array", json!(["object"])),
    ]
    .into_iter()
    .map(|(key, ty, kinds)| {
        json!({
            "if":{"required":[key],"properties":{key:{"type":ty}}},
            "then":{"properties":{"value":{"properties":{"type":{"enum":kinds}}}}}
        })
    })
    .collect();
    schema["allOf"] = Value::Array(constraints);
    schema
}

#[cfg(any(feature = "http", feature = "sql"))]
fn compose_definitions(defs: &mut Map<String, Value>, fragment: &mut Value, expression_slot: &str) {
    let mut local = fragment
        .as_object_mut()
        .expect("domain fragment")
        .remove("$defs")
        .expect("domain definitions");
    *local
        .get_mut(expression_slot)
        .expect("domain expression slot") = reference("expr");
    for (name, body) in std::mem::take(local.as_object_mut().expect("domain definitions")) {
        assert!(
            defs.insert(name, body).is_none(),
            "domain schema definition collision"
        );
    }
}
/// Assemble a self-contained Draft 2020-12 schema for the selected, compiled-in domains.
pub fn multi_flow_schema_json(_domains: DomainSet) -> Value {
    let expr = reference("expr");
    let name = reference("name");
    let steps = json!({"type":"array","minItems":1,"items":reference("step")});
    let count = json!({"type":"integer","minimum":1,"maximum":10000});
    let direct = record(&["step", "output"], json!({"step":name,"output":name}));
    let named = record(&["step", "name"], json!({"step":name,"name":name}));
    let mut defs = Map::new();
    defs.insert(
        "include".into(),
        record(
            &["include"],
            json!({
                "include":reference("includePath"),"prefix":reference("includePrefix")
            }),
        ),
    );
    defs.insert(
        "includePath".into(),
        json!({"type":"string","minLength":1,"pattern":"\\.ya?ml$"}),
    );
    defs.insert(
        "includePrefix".into(),
        json!({"type":"string","pattern":"^[A-Za-z_][A-Za-z0-9_]*$"}),
    );
    let includes = json!({"oneOf":[reference("includePath"), array(json!({"oneOf":[
        reference("includePath"), record(&["path"],json!({"path":reference("includePath"),"prefix":reference("includePrefix")}))
    ]}))]});
    defs.insert(
        "name".into(),
        json!({"type":"string","minLength":1,"pattern":"\\S"}),
    );
    defs.insert("stepRef".into(), json!({"oneOf":[named,direct]}));
    defs.insert("typedValue".into(), typed_value());
    let expressions = [
        json!({"type": "string"}),
        reference("stepRef"),
        variant("input", name.clone()),
        variant("output", reference("stepRef")),
        variant("literal", json!(true)),
        variant("typed", reference("typedValue")),
        variant("iteration_failures", json!({"const": true})),
        variant("calc", name.clone()),
        variant(
            "coalesce",
            json!({"type": "array", "minItems": 1, "items": expr}),
        ),
        variant("concat", array(expr.clone())),
        variant("string", expr.clone()),
        variant("object", map(expr.clone())),
        variant("array", array(expr.clone())),
        variant("merge", array(expr.clone())),
        variant(
            "map",
            record(
                &["items", "as", "max_items", "value"],
                json!({"items":expr, "as":name, "index_as":name,
                "max_items":{"type":"integer","minimum":1,"maximum":usize::MAX}, "value":expr}),
            ),
        ),
        variant(
            "filter",
            record(
                &["items", "as", "max_items", "where"],
                json!({"items":expr, "as":name,
                "max_items":{"type":"integer","minimum":1,"maximum":usize::MAX}, "where":reference("condition")}),
            ),
        ),
        variant(
            "get",
            record(
                &["value", "path"],
                json!({
                    "value": expr, "default": expr,
                    "path": array(json!({"oneOf":[{"type":"string"},{"type":"integer","minimum":0,"maximum":u64::MAX}]}))
                }),
            ),
        ),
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
        reference("include"),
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
    let mut props = json!({
        "schema_version":{"const":2},
        "includes":includes,
        "editor":record(&[],json!({"nodes":map(record(&["x","y"],json!({"x":{"type":"number"},"y":{"type":"number"}})))})),
        "flow":record(&["name"],json!({
            "name":name,"steps":steps,
            "inputs":array(record(&["name"],json!({"name":name,"default":{"if":{"type":"object","required":["typed"],"maxProperties":1},"then":{"properties":{"typed":reference("typedValue")}}},"sensitive":{"type":"boolean"}}))),
            "outputs":array(record(&["name","value"],json!({"name":name,"value":expr})))
        }))
    });
    #[cfg(any(feature = "http", feature = "sql"))]
    let mut kinds = kinds;
    #[cfg(feature = "http")]
    if _domains.http {
        let mut fragment = http_flow::http_step_schema_json();
        compose_definitions(&mut defs, &mut fragment, "httpValueRef");
        props["apis"] = map(reference("httpApi"));
        props["apis"]["propertyNames"] = name.clone();
        for action in fragment["oneOf"].as_array_mut().unwrap().drain(..) {
            kinds.push(step("http", action));
        }
    }
    #[cfg(feature = "sql")]
    if _domains.sql {
        let mut sql = sql_flow::sql_step_schema_json();
        compose_definitions(&mut defs, &mut sql, "sqlValueRef");
        let dialect = sql["properties"]["dialect"].clone();
        let mode = sql["properties"]["mode"].clone();
        sql["properties"]["datasource"] = name.clone();
        sql["properties"]["transaction"] = json!({"anyOf":[name,{"type":"null"}]});
        sql["if"] =
            json!({"required":["transaction"],"properties":{"transaction":{"type":"string"}}});
        sql["then"] = json!({"properties":{"dry_run":{"const":false}}});
        sql["properties"]["exports"]["propertyNames"] = name.clone();
        kinds.push(step("sql", sql));
        let mut transaction = record(
            &["datasource", "dialect", "transaction", "action"],
            json!({
                "datasource": name, "dialect": dialect, "transaction": name,
                "action": {"enum": ["begin", "commit", "rollback"]},
                "isolation": {"enum": ["serializable", "read_committed", "repeatable_read"]},
                "mode": mode, "dry_run": {"type": "boolean"}
            }),
        );
        transaction["allOf"] = json!([
            {"if":{"properties":{"dialect":{"const":"sqlite"}}},"then":{"properties":{"isolation":{"const":"serializable"}}}},
            {"if":{"properties":{"action":{"enum":["commit","rollback"]}}},"then":{"properties":{
                "mode":{"const":"read_only"},"isolation":{"const":"serializable"},"dry_run":{"const":false}
            }}}
        ]);
        kinds.push(step("sql_transaction", transaction));
        props["datasources"] = map(record(
            &["dialect"],
            json!({"dialect":dialect,"write_policy":{"type":"object","$ref":"#/$defs/sqlWritePolicy"},"sensitive":{"type":"boolean"}}),
        ));
        props["datasources"]["propertyNames"] = name;
    }
    props["flow"]["properties"]["steps"]["minItems"] = json!(0);
    defs.insert("step".into(), json!({"oneOf":kinds}));
    let mut schema = record(&["schema_version", "flow"], props);
    // `properties` also matches when includes is absent. An empty include list
    // cannot supply steps, so both cases require a nonempty local step list.
    schema["allOf"] = json!([{
        "if":{"properties":{"includes":{"type":"array","maxItems":0}}},
        "then":{"properties":{"flow":{"required":["steps"],"properties":{"steps":{"minItems":1}}}}}
    }]);
    schema["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    // Each standalone domain selection has its own schema identity.
    schema["$id"] = json!(format!(
        "urn:postman-flow:schema:v2:http:{}:sql:{}",
        _domains.http && cfg!(feature = "http"),
        _domains.sql && cfg!(feature = "sql")
    ));
    schema["title"] = json!("postman-flow document v2");
    schema["$defs"] = Value::Object(defs);
    schema
}
