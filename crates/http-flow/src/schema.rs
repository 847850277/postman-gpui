//! JSON-shaped HTTP action fields for hosts that compose their own expression language.
use serde_json::{json, Value};

/// HTTP action alternatives and their definitions. A composing host supplies the
/// expression schema at `httpValueRef`, adds its common step fields to each
/// alternative, and references `httpApi` for entries in its API catalog.
pub fn http_step_schema_json() -> Value {
    let expr = json!({"$ref":"#/$defs/httpValueRef"});
    let name = json!({"type":"string","pattern":r"\S"});
    let header_name = json!({"type":"string","pattern":r"^[!#$%&'*+.^_`|~0-9A-Za-z-]+$"});
    let jsonpath = json!({"type":"string","maxLength":4096,"pattern":r#"^\$(?:\.[^.\[\]*?]+|\[(?:[0-9]+|\*|'(?:[^'\\\r\n]|\\['\\])*'|"(?:[^"\\\r\n]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*")\])*$"#});
    // Dynamic references are checked at execution. Literal URL/header values
    // (including the typed encoding) can be checked during authoring.
    let text_field = |literal: &Value| {
        json!({
            "allOf":[expr,{"if":{"type":"string"},"then":literal},{"properties":{
                "literal":literal, "typed":{"properties":{"value":{"properties":{
                    "type":{"const":"string"},"value":literal
                }}}}
            }}]
        })
    };
    let request = json!({
        "type":"object","additionalProperties":false,"required":["method","url"],
        "if":{"required":["auth"]},"then":{"properties":{"body":{"properties":{"kind":{"enum":["none","url_encoded"]}}}}},
        "properties":{
            "method":{"enum":["GET","POST","PUT","DELETE","PATCH","HEAD","OPTIONS"]},
            "url":text_field(&name), "headers":{"type":"array","items":{"$ref":"#/$defs/httpHeader"}},
            "query":{"type":"array","maxItems":1000,"items":{"$ref":"#/$defs/httpParameter"}},
            "body":{"$ref":"#/$defs/httpBody"}, "auth":{"$ref":"#/$defs/httpAuth"},
            "options":{"$ref":"#/$defs/httpOptions"}
        }
    });
    let api_call = json!({
        "type":"object","additionalProperties":false,"required":["api"],
        "properties":{"api":name,"bindings":{"type":"object","propertyNames":name,"additionalProperties":expr}}
    });
    let alternatives = [request.clone(), api_call].map(|mut action| {
        action["properties"]["checks"] =
            json!({"type":"array","items":{"$ref":"#/$defs/httpCheck"}});
        action["properties"]["exports"] =
            json!({"type":"array","items":{"$ref":"#/$defs/httpExport"}});
        action
    });
    let check = |kind: &str, fields: &[(&str, Value)]| {
        let mut required = vec!["kind"];
        let mut properties = json!({"kind":{"const":kind}});
        for (key, schema) in fields {
            required.push(key);
            properties[key] = schema.clone();
        }
        json!({"type":"object","additionalProperties":false,"required":required,"properties":properties})
    };
    json!({
        "oneOf":alternatives,
        "$defs":{
            "httpValueRef":{},
            "httpRequest":request,
            "httpApi":{"type":"object","additionalProperties":false,"required":["request"],"properties":{
                "parameters":{"type":"array","items":name,"uniqueItems":true},
                "request":{"$ref":"#/$defs/httpRequest"}
            }},
            "httpHeader":{"type":"object","additionalProperties":false,"required":["name","value"],"properties":{"name":text_field(&header_name),"value":expr}},
            "httpParameter":{"type":"object","additionalProperties":false,"required":["name","value"],"properties":{"name":expr,"value":expr}},
            "httpBody":{"oneOf":[
                check("none", &[]),
                {"type":"object","additionalProperties":false,"required":["kind","value"],"properties":{
                    "kind":{"enum":["raw","json","json_template","file","url_encoded"]},"value":expr
                }},
                check("url_encoded",&[("fields",json!({"type":"array","maxItems":1000,"items":{"$ref":"#/$defs/httpParameter"}}))])
            ]},
            "httpAuth":{"type":"object","additionalProperties":false,"required":["type","secret"],"properties":{
                "type":{"const":"hmac_sha256"},"secret":expr,"param":{"type":"string","pattern":"^[A-Za-z0-9._~-]+$"}
            }},
            "httpOptions":{"type":"object","additionalProperties":false,"properties":{
                "timeout_ms":{"type":"integer","minimum":0},
                "max_redirect_hops":{"type":"integer","minimum":0,"maximum":u32::MAX},
                "redirect_policy":{"enum":["follow","do_not_follow"]}
            }},
            "httpCheck":{"oneOf":[
                check("status",&[("equals",json!({"type":"integer","minimum":100,"maximum":599}))]),
                check("redirects",&[("equals",json!({"type":"integer","minimum":0}))]),
                check("error",&[("equals",json!({"enum":["timeout","redirect-limit","network","invalid-request","invalid-response","response-too-large","cancelled"]}))]),
                check("header_exists",&[("name",header_name.clone())]),
                check("header_contains",&[("name",header_name.clone()),("equals",expr.clone())]),
                check("body_contains",&[("equals",expr.clone())]),
                check("json",&[("path",jsonpath.clone()),("predicate",json!({"enum":["eq","ne","gt","gte","lt","lte","in","len"]})),("expected",expr.clone())]),
                check("json",&[("path",jsonpath.clone()),("predicate",json!({"enum":["exists","not_null"]}))]),
                check("json",&[("path",jsonpath.clone()),("predicate",json!({"const":"matches"})),("pattern",json!({"type":"string","maxLength":4096}))]),
                check("jsonpath",&[("path",jsonpath.clone()),("equals",expr.clone())])
            ]},
            "httpExport":{"type":"object","additionalProperties":false,"required":["name","path"],"properties":{
                "name":name,"path":jsonpath,"sensitive":{"type":"boolean"}
            }}
        }
    })
}
