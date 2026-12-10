//! The v1 forms are an editing projection. Only the field explicitly edited is
//! written back; unrepresentable v2 expressions use the readonly YAML inspector.
use super::*;
use postman_flow::{HttpRequestSource, HttpStepDefinition};

fn expr(value: &Value) -> Option<Value> {
    if value.is_string() {
        return Some(json!({"literal":value}));
    }
    let object = value.as_object()?;
    if object.contains_key("step") {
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
            json!({kind:v.as_array()?.iter().map(expr).collect::<Option<Vec<_>>>()?})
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
    let mut step: Value = yaml_serde::from_str(source).ok()?;
    if version == 2 {
        if step["kind"] != "http"
            || step.get("api").is_some()
            || step.get("query").is_some()
            || step.get("precondition").is_some()
            || step.get("known_issue").is_some()
            || step["body"].get("fields").is_some()
        {
            return None;
        }
        let mut request = step.as_object_mut()?.clone();
        let method = request
            .get("method")?
            .as_str()?
            .parse::<HttpMethod>()
            .ok()?;
        request.insert("method".into(), json!(method.to_string()));
        for key in ["id", "name", "when", "checks", "exports"] {
            request.remove(key);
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
        let mut projected = json!({"id":step["id"],"name":step.get("name").cloned().unwrap_or_else(|| step["id"].clone()),"request":request});
        if let Some(when) = step.get("when") {
            projected["when"] = condition(when)?;
        }
        if let Some(exports) = step.get("exports") {
            projected["exports"] = exports.clone();
        }
        if let Some(checks) = step.get("checks") {
            let mut checks = checks.clone();
            for c in checks.as_array_mut()? {
                if matches!(
                    c["kind"].as_str(),
                    Some("jsonpath" | "body_contains" | "header_contains")
                ) {
                    c["equals"] = expr(&c["equals"])?;
                }
            }
            projected["checks"] = checks;
        }
        step = projected;
    }
    let mut doc = postman_flow::parse_flow_yaml(
        &json!({"schema_version":1,"flow":{"name":"HTTP form","steps":[step]}}).to_string(),
    )
    .ok()?;
    let step = doc.flow.steps.pop()?;
    matches!(step.request, HttpRequestSource::Inline(_)).then_some(step)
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
