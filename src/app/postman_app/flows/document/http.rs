//! Inline HTTP fields share a codec with the request inspector. Unsupported
//! expressions stay in the original YAML, outside the editable projection.
use super::*;
use postman_flow::HttpStepDefinition;

fn expr(value: &Value) -> Option<Value> {
    if value.is_string() {
        return Some(json!({"literal":value}));
    }
    let object = value.as_object()?;
    if object.len() == 2 && object.contains_key("step") {
        return Some(
            json!({"output":{"step":value["step"],"name":value.get("name").or_else(|| value.get("output"))?}}),
        );
    }
    if object.len() != 1 {
        return None;
    }
    let (kind, v) = object.iter().next()?;
    Some(match kind.as_str() {
        "literal" | "input" | "output" | "calc" => value.clone(),
        "concat" | "coalesce" | "array" => {
            let items = v.as_array()?;
            // TextTemplate flattens nested concats and unwraps a single part.
            // In v2 an explicit concat also performs a typed conversion to text.
            if kind == "concat"
                && (items.len() == 1 || items.iter().any(|item| item.get("concat").is_some()))
            {
                return None;
            }
            json!({kind:items.iter().map(expr).collect::<Option<Vec<_>>>()?})
        }
        "object" => {
            json!({kind:v.as_object()?.iter().map(|(k,v)| Some((k.clone(),expr(v)?))).collect::<Option<serde_json::Map<_,_>>>()?})
        }
        "string" => json!({kind:expr(v)?}),
        _ => return None,
    })
}
fn condition(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    if object.len() != 1 {
        return None;
    }
    let (kind, v) = object.iter().next()?;
    Some(match kind.as_str() {
        "and" | "or" => {
            json!({kind:v.as_array()?.iter().map(condition).collect::<Option<Vec<_>>>()?})
        }
        "not" => json!({kind:condition(v)?}),
        _ => json!({kind:v.as_array()?.iter().map(expr).collect::<Option<Vec<_>>>()?}),
    })
}
pub(super) fn project(source: &str, version: u64) -> Option<HttpStepDefinition> {
    // YAML mappings reject duplicate keys before conversion to a JSON object.
    let tree: yaml_serde::Value = yaml_serde::from_str(source).ok()?;
    let mut step: Value = yaml_serde::from_value(tree).ok()?;
    if version == 2 {
        if step["kind"] != "http" || step.get("api").is_some() {
            return None;
        }
        let mut request = std::mem::take(step.as_object_mut()?);
        let method = request
            .get("method")?
            .as_str()?
            .parse::<HttpMethod>()
            .ok()?;
        request.insert("method".into(), json!(method.to_string()));
        for key in ["id", "name", "when", "checks", "exports"] {
            if let Some(field) = request.remove(key) {
                step[key] = field;
            }
        }
        request.insert("url".into(), expr(request.get("url")?)?);
        if let Some(headers) = request.get_mut("headers") {
            for h in headers.as_array_mut()? {
                h["name"] = expr(&h["name"])?;
                h["value"] = expr(&h["value"])?;
            }
        }
        if let Some(body) = request.get_mut("body") {
            if let Some(v) = body.get_mut("value") {
                *v = expr(v)?;
            }
        }
        if let Some(auth) = request.get_mut("auth") {
            if let Some(secret) = auth.get_mut("secret") {
                *secret = expr(secret)?;
            }
        }
        step["request"] = Value::Object(request);
        if let Some(when) = step.get_mut("when") {
            *when = condition(when)?;
        }
        if let Some(checks) = step.get_mut("checks") {
            for c in checks.as_array_mut()? {
                if matches!(
                    c["kind"].as_str(),
                    Some("jsonpath" | "body_contains" | "header_contains")
                ) {
                    c["equals"] = expr(&c["equals"])?;
                }
            }
        }
    }
    postman_flow::decode_http_step(step).ok()
}
/// Serialize the complete native subset. Keep empty steps and unfinished
/// fields in the draft. Only Check and Run require a compilable document.
pub(super) fn yaml(flow: &FlowDefinition) -> Result<String, String> {
    #[derive(serde::Serialize)]
    struct Document<'a> {
        schema_version: u8,
        flow: Fields<'a>,
    }
    #[derive(serde::Serialize)]
    struct Fields<'a> {
        name: &'a str,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        inputs: Vec<Value>,
        steps: Vec<Value>,
    }
    if !flow.outputs.is_empty() {
        return Err("Flow outputs require source YAML.".into());
    }
    let mut steps = Vec::with_capacity(flow.steps.len());
    for step in &flow.steps {
        let Value::Object(mut fields) =
            postman_flow::encode_http_step(step).map_err(|e| e.to_string())?
        else {
            return Err("Expected an HTTP step mapping.".into());
        };
        // v2 places the request fields alongside id, name, when, checks and exports.
        let Some(Value::Object(request)) = fields.remove("request") else {
            return Err("Expected an inline HTTP request.".into());
        };
        fields.extend(request);
        steps.push(Value::Object(fields));
    }
    yaml_serde::to_string(&Document {
        schema_version: 2,
        flow: Fields {
            name: &flow.name,
            inputs: flow.inputs.iter().map(inputs::encode).collect(),
            steps,
        },
    })
    .map_err(|e| e.to_string())
}

pub(super) fn edit(edit: &StepEdit) -> Result<Option<(&'static str, Option<Value>)>, String> {
    let parse = |s: Result<String, postman_flow::DocumentError>| {
        s.map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
    };
    Ok(Some(match edit {
        StepEdit::Name(v) => ("name", Some(json!(v))),
        StepEdit::Method(v) => ("method", Some(json!(v.to_string()))),
        StepEdit::Url(v) => ("url", Some(parse(postman_flow::write_text_expression(v))?)),
        StepEdit::Headers(v) => (
            "headers",
            Some(parse(postman_flow::write_header_expressions(v))?),
        ),
        StepEdit::Body(v) => ("body", Some(parse(postman_flow::write_body_expression(v))?)),
        StepEdit::Condition(v) => (
            "when",
            v.as_ref()
                .map(|v| parse(postman_flow::write_condition_expression(v)))
                .transpose()?,
        ),
        StepEdit::Checks(v) => (
            "checks",
            Some(Value::Array(
                v.iter()
                    .map(|v| parse(postman_flow::write_response_check(v)))
                    .collect::<Result<_, _>>()?,
            )),
        ),
        StepEdit::Exports(v) => (
            "exports",
            Some(json!(v
                .iter()
                .map(|v| json!({"name":v.name,"path":v.json_path,"sensitive":v.sensitive}))
                .collect::<Vec<_>>())),
        ),
        StepEdit::Invalid => return Ok(None),
    }))
}
