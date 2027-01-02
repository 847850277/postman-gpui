use super::*;
use serde_json::json;

#[test]
fn repeated_credential_headers_protect_neutral_echoes() {
    let mut inspector = HttpInspector::default();
    inspector.observe(
        &json!({
            "Authorization": ["Bearer CANARY"],
            "Set-Cookie": [["sid=COOKIE_VALUE; Path=/"]]
        }),
        false,
    );
    let preview =
        inspector.inspect_value("echo", &json!(["CANARY", "COOKIE_VALUE", "visible"]), false);
    assert_eq!(
        preview.value().unwrap(),
        &json!(["[REDACTED]", "[REDACTED]", "visible"])
    );
}

#[test]
fn private_null_only_masks_its_own_slot() {
    let mut inspector = HttpInspector::default();
    let preview = inspector.inspect_value(
        "value",
        &json!({"token":null,"public":null,"name":"nullable"}),
        false,
    );
    assert_eq!(
        preview.value().unwrap(),
        &json!({"token":"[REDACTED]","public":null,"name":"nullable"})
    );
    assert!(!inspector.is_sensitive("other", &Value::Null));
}

#[test]
fn host_credentials_cover_typed_scalars_and_escaped_json_in_text() {
    let mut inspector =
        HttpInspector::with_host_secrets(|value| value.to_json().to_string().contains("314159"));
    let preview = inspector.inspect_value(
        "payload",
        &json!({
            "count": 314159,
            "message": r#"{"note":"31415\u0039"}"#,
            "public": 42
        }),
        false,
    );
    assert_eq!(
        preview.value().unwrap(),
        &json!({"count":"[REDACTED]", "message":"[REDACTED]", "public":42})
    );
    assert!(inspector.is_sensitive("count", &json!(314159)));
    assert!(!inspector.is_sensitive("public", &json!(42)));
}

#[test]
fn host_event_redaction_preserves_original_policy_and_existing_markers() {
    let mut host = HttpInspector::default();
    host.protect("host-SYNTH");
    for local in [false, true] {
        let mut protocol = HttpInspector::default();
        let response = postman_http::HttpResponse::new(
            200,
            vec![],
            json!({
                "password":"protocol-SYNTH", "echo":"host-SYNTH", "ok":42
            })
            .to_string(),
        );
        let inspection = if local {
            protocol.response_for_local_inspection(&response)
        } else {
            protocol.response(&response)
        };
        let original = inspection.original_json().map(str::to_owned);
        let event = host.redact_event(crate::HttpEvent::ResponseReceived {
            step_id: "fetch".into(),
            status: 200,
            elapsed_ms: 0,
            inspection,
        });
        let crate::HttpEvent::ResponseReceived { inspection, .. } = &event else {
            unreachable!()
        };
        assert!(!inspection.json().unwrap().contains("SYNTH"));
        assert!(!format!("{event:?}").contains("SYNTH"));
        assert_eq!(inspection.value().unwrap()["body"]["value"]["ok"], 42);
        assert_eq!(inspection.original_json(), original.as_deref());
        assert!(inspection
            .redacted_paths()
            .contains(&"/body/value/password".into()));
        assert!(inspection
            .redacted_paths()
            .contains(&"/body/value/echo".into()));
        assert_eq!(host.redact_event(event.clone()), event);
    }
}

#[test]
fn additional_redaction_never_leaks_keys_in_paths_or_restores_truncated_values() {
    let mut protocol = HttpInspector::default();
    let mut host = HttpInspector::default();
    host.protect("private-key-SYNTH");
    let value = protocol.inspect_value(
        "rows",
        &json!({"private-key-SYNTH":{"password":"secret"}}),
        false,
    );
    let redacted = host.redact_inspection(&value);
    assert_eq!(redacted.redacted_paths(), [""]);
    assert!(!format!("{redacted:?}").contains("SYNTH"));
    assert_eq!(redacted.original_json(), value.original_json());

    let large = protocol.inspect_value("rows", &json!(vec![0; MAX_NODES + 1]), false);
    assert!(large.is_truncated());
    assert_eq!(host.redact_inspection(&large), large);

    let explicit = protocol.inspect_value("rows", &json!("secret"), true);
    assert_eq!(host.redact_inspection(&explicit).kind(), "redacted");
}

#[test]
fn generic_local_originals_respect_raw_limits_and_redact_secret_aliases() {
    let mut inspector = HttpInspector::default();
    inspector.protect("connection-SYNTH");
    let value = json!({"alias":"connection-SYNTH", "ordinary":42});
    let preview = inspector.inspect_value("rows", &value, false);
    assert_eq!(preview.value().unwrap()["ordinary"], 42);
    assert!(!preview.json().unwrap().contains("SYNTH"));
    assert!(!format!("{preview:?}").contains("SYNTH"));
    assert!(preview.original_json().unwrap().contains("SYNTH"));
    let large = inspector.inspect_value("secret", &json!("x".repeat(MAX_BYTES * 4)), true);
    assert!(large.original_json().is_none());
    assert_eq!(large.kind(), "redacted");
}

#[test]
fn typed_values_and_redaction_metadata_are_distinct() {
    let r = Redactor::default();
    for value in [
        json!(null),
        json!(false),
        json!(0),
        json!(""),
        json!([]),
        json!({}),
        json!({"nested":[false,0,null]}),
    ] {
        let inspected = r.inspect("value", &value, false);
        assert_eq!(inspected.value(), Some(&value));
        assert_eq!(
            serde_json::from_str::<Value>(&inspected.json().unwrap()).unwrap(),
            value
        );
        assert!(inspected.redacted_paths().is_empty());
        assert!(inspected.original_json().is_none());
    }
    let literal = r.inspect("value", &json!("[REDACTED]"), false);
    assert_eq!(literal.kind(), "string");
    let secret = r.inspect("value", &json!({"hidden_shape":[1,2,3]}), true);
    assert_eq!(secret.kind(), "redacted");
    assert_eq!(secret.redacted_paths(), [""]);
    assert_eq!(secret.json().unwrap(), "\"[REDACTED]\"");
}

#[test]
fn credentials_echoes_and_encoded_values_never_reach_copy_or_debug() {
    let mut r = Redactor::default();
    r.headers(&[
        ("Authorization".into(), "Bearer auth-SYNTH".into()),
        (
            "Set-Cookie".into(),
            "sid=cookie-SYNTH; Path=/; HttpOnly".into(),
        ),
    ]);
    r.url("https://user-SYNTH:pass-SYNTH@example.test/?token=query-SYNTH#fragment-SYNTH");
    r.discover(&json!({"nested":{"api_key":"key-SYNTH"}}));
    r.remember(&json!("quote\"SYNTH"));
    let value = json!({"safe":{"zero":0,"false":false,"path":"/"}, "nested":{"password":"new-SYNTH"}, "echo":["auth-SYNTH","cookie-SYNTH","query-SYNTH","key-SYNTH","user-SYNTH","pass-SYNTH","fragment-SYNTH","quote\\\"SYNTH"], "encoded":"{\"token\":\"encoded-SYNTH\"}"});
    let inspected = r.inspect("value", &value, false);
    let copy = inspected.json().unwrap();
    assert!(!copy.contains("SYNTH"), "{copy}");
    assert!(!format!("{inspected:?}").contains("SYNTH"));
    assert_eq!(inspected.value().unwrap()["safe"], value["safe"]);
    assert!(!inspected.redacted_paths().is_empty());
    assert!(!format!("{r:?}").contains("SYNTH"));
}

#[test]
fn size_node_depth_and_secret_budgets_are_explicit() {
    let r = Redactor::default();
    for v in [
        json!("x".repeat(MAX_BYTES + 1)),
        json!(vec![0; MAX_NODES + 1]),
        json!("\u{0}".repeat(MAX_BYTES / 2)),
    ] {
        let inspected = r.inspect("value", &v, false);
        assert!(inspected.is_truncated());
        assert!(inspected.json().is_none());
    }
    let mut exhausted = r;
    exhausted.remember(&json!("secret".repeat(MAX_SECRET_BYTES)));
    assert_eq!(
        exhausted.inspect("value", &json!(true), false).kind(),
        "redacted"
    );
}

#[test]
fn form_and_multipart_credentials_and_literal_redaction_paths() {
    use postman_http::request::{MultipartPart, RequestBody};
    let mut r = Redactor::default();
    r.body(&RequestBody::UrlEncoded(
        "password=form-SYNTH&ok=123".into(),
    ));
    r.body(&RequestBody::Multipart(vec![MultipartPart::text(
        "api-key",
        "multipart-SYNTH",
    )]));
    let v = r.inspect(
        "body",
        &json!({"echo":"form-SYNTH multipart-SYNTH","literal":"[REDACTED]","zero":0}),
        false,
    );
    assert_eq!(v.redacted_paths(), ["/echo"]);
    assert!(!v.json().unwrap().contains("SYNTH"));
    assert_eq!(v.value().unwrap()["zero"], json!(0));
}

#[test]
fn ordinary_query_values_do_not_mask_output_values_or_keys() {
    let mut r = Redactor::default();
    r.url("https://example.test/?page=1&user=id&q=widget");
    let value = json!({"id":1,"width":10,"name":"order-123","kind":"widget"});
    let inspected = r.inspect("result", &value, false);
    assert_eq!(inspected.value(), Some(&value));
    assert!(inspected.redacted_paths().is_empty());
    // Short, explicitly sensitive credentials must still be protected.
    r.url("https://example.test/?token=1");
    assert_eq!(r.inspect("result", &json!(1), false).kind(), "redacted");
}

#[test]
fn opaque_header_padding_is_not_a_cookie_secret() {
    let mut r = Redactor::default();
    r.headers(&[
        ("Authorization".into(), "Basic dXNlcjE6cA==".into()),
        ("X-Api-Key".into(), "opaque==".into()),
        ("Cookie".into(), "sid=cookie-SYNTH; csrf=csrf-SYNTH".into()),
    ]);
    let inspected = r.inspect(
        "result",
        &json!({
            "formula":"a=b", "padding":"==", "basic":"dXNlcjE6cA==",
            "api":"opaque==", "sid":"cookie-SYNTH", "csrf":"csrf-SYNTH"
        }),
        false,
    );
    assert_eq!(inspected.value().unwrap()["formula"], "a=b");
    assert_eq!(inspected.value().unwrap()["padding"], "==");
    // Workspace dependencies can enable serde_json/preserve_order. Verify the
    // exact redacted locations without depending on object traversal order.
    let mut paths = inspected.redacted_paths().to_vec();
    paths.sort_unstable();
    assert_eq!(paths, ["/api", "/basic", "/csrf", "/sid"]);
}

#[test]
fn credential_names_do_not_include_unrelated_words_or_metadata() {
    let mut r = Redactor::default();
    let value = json!({"token_count":42,"secretary":"Ada","tokenizer":"word",
        "password_policy":"strong","clientSecretLength":32});
    r.discover(&value);
    assert_eq!(r.inspect("result", &value, false).value(), Some(&value));
    assert_eq!(
        r.inspect("token_count", &json!(42), false).value(),
        Some(&json!(42))
    );
    for name in [
        "token",
        "access_token",
        "refreshToken",
        "X-Auth-Token",
        "client_secret",
        "clientSecret",
        "password",
        "dbPassword",
        "API_KEY",
        "apiKey",
        "X-API-Key",
        "Authorization",
        "Proxy-Authorization",
        "Cookie",
        "Set-Cookie",
        "session_id",
        "secret_key",
        "clientSecretKey",
        "awsSecretAccessKey",
        "passwordHash",
        "accessTokenValue",
        "secretValue",
        "credentials",
        "clientCredentials",
        "X-Credentials",
    ] {
        assert!(sensitive_name(name), "{name}");
        assert_eq!(
            r.inspect(name, &json!("SYNTH"), false).kind(),
            "redacted",
            "{name}"
        );
    }
}

#[test]
fn cors_credentials_policy_is_not_a_secret_or_an_echo_pattern() {
    for name in [
        "access-control-allow-credentials",
        "Access-Control-Allow-Credentials",
    ] {
        let mut r = Redactor::default();
        r.headers(&[(name.into(), "true".into())]);
        let value = json!({name:"true", "enabled":true, "text":"return true", "credentials":"private-SYNTH"});
        r.discover(&value);
        let inspected = r.inspect("response", &value, false);
        let safe = inspected.value().unwrap();
        assert_eq!(safe[name], "true");
        assert_eq!(safe["enabled"], true);
        assert_eq!(safe["text"], "return true");
        assert_eq!(safe["credentials"], "[REDACTED]");
    }
}

#[test]
fn url_credentials_are_masked_in_raw_decoded_and_encoded_forms() {
    let mut r = Redactor::default();
    r.url("https://user%40example:p%40ss%20word@example.test/?token=hello%20world&api_key=a%2bb#fragment%20secret");
    for value in [
        "user@example",
        "user%40example",
        "p@ss word",
        "p%40ss%20word",
        "p%40ss+word",
        "hello world",
        "hello%20world",
        "hello+world",
        "a+b",
        "a%2bb",
        "a%2Bb",
        "fragment secret",
        "fragment%20secret",
    ] {
        let inspected = r.inspect("echo", &json!(format!("echo: {value}")), false);
        assert_eq!(inspected.kind(), "redacted", "{value}");
        assert!(!inspected.json().unwrap().contains(value));
    }
    // A literal plus in userinfo must not be decoded as a form space.
    let mut plus = Redactor::default();
    plus.url("https://user:p+ss@example.test/");
    assert_eq!(
        plus.inspect("echo", &json!("p+ss"), false).kind(),
        "redacted"
    );
    assert_eq!(
        plus.inspect("echo", &json!("p ss"), false).value(),
        Some(&json!("p ss"))
    );
}

#[test]
fn large_binary_and_plain_text_bodies_keep_truthful_metadata() {
    use postman_http::HttpResponse;
    for (response, reason) in [
        (
            HttpResponse::new(200, vec![], "large".repeat(2000)),
            Some("Body size limit exceeded"),
        ),
        (
            HttpResponse::from_bytes(200, vec![], vec![0, 255, 1], None),
            Some("Binary contents"),
        ),
        (HttpResponse::new(200, vec![], "plain reply".into()), None),
        (HttpResponse::new(204, vec![], String::new()), None),
    ] {
        let expected_bytes = response.body_bytes().len();
        let preview = HttpInspector::default().response_for_local_inspection(&response);
        let resp = preview.value().unwrap();
        assert_eq!(resp["body"]["bytes"], expected_bytes);
        if let Some(reason) = reason {
            assert!(preview.json().unwrap().contains(reason));
            assert!(preview.original_json().unwrap().contains(reason));
        } else {
            assert!(resp["body"]["value"].is_string());
        }
    }
}

#[test]
fn forms_keep_duplicate_fields_and_file_previews_hide_local_paths() {
    use postman_http::{
        request::{HttpMethod, Request, RequestBody},
        HttpResponse,
    };
    for body in [
        RequestBody::UrlEncoded("q=one&q=two&password=form-SYNTH".into()),
        RequestBody::File("/does/not/exist/private-SYNTH".into()),
    ] {
        let mut inspector = HttpInspector::default();
        let mut request = Request::new(HttpMethod::POST, "https://example.test");
        request.body = body;
        let response = HttpResponse::new(
            200,
            vec![(
                "Content-Type".into(),
                "application/x-www-form-urlencoded; charset=utf-8".into(),
            )],
            "q=one&q=two&token=resp-SYNTH".into(),
        );
        let sent = inspector.request_for_local_inspection(&request);
        let received = inspector.response_for_local_inspection(&response);
        for preview in [&sent, &received] {
            assert!(!preview.json().unwrap().contains("SYNTH"));
            assert!(!preview.original_json().unwrap().contains("/does/not/exist"));
        }
        assert_eq!(
            received.value().unwrap()["body"]["value"],
            json!([{"q":"one"},{"q":"two"},{"token":"[REDACTED]"}])
        );
    }
}

#[test]
fn deeply_nested_secrets_are_registered_and_fail_closed_past_preview_depth() {
    let wrap = |depth: usize, leaf: Value| -> Value {
        (0..depth).fold(leaf, |acc, _| Value::Array(vec![acc]))
    };

    // Depth 12 (within preview depth 32): registers descendant secret without exhausting.
    let mut inspector = HttpInspector::default();
    inspector.observe(&wrap(12, json!("DEEP-CANARY")), true);
    assert!(inspector.is_sensitive("echo", &json!("DEEP-CANARY")));
    assert!(!inspector.is_sensitive("public", &json!("visible")));

    // Depth 40 (beyond preview depth 32): fails closed rather than dropping the secret.
    let mut deep = HttpInspector::default();
    deep.observe(&wrap(40, json!("TOO-DEEP-CANARY")), true);
    assert!(deep.is_sensitive("echo", &json!("anything")));
}

#[test]
fn aborted_traversal_discards_private_pointer_prefixes() {
    let mut inspector = HttpInspector::default();
    let deep = (0..35).fold(json!(1), |value, _| json!([value]));
    let truncated = inspector.inspect_value(
        "body",
        &json!({"CRED-CANARY":{"password":"abcxyz"},"z":deep}),
        false,
    );
    assert!(truncated.is_truncated());
    assert!(truncated.redacted_paths().is_empty());
    inspector.observe_named("Authorization", &json!("Bearer CRED-CANARY"), false);
    let safe = inspector.redact_inspection(&truncated);
    assert!(!format!("{safe:?}").contains("CRED-CANARY"));
    let value = inspector.inspect_value("body", &json!({"password":"abcxyz"}), false);
    assert!(
        value.retained_byte_len()
            >= value.byte_len() + value.original_json().unwrap().len() + "/password".len()
    );
}

#[test]
fn credential_revision_tracks_new_secrets_including_url_userinfo() {
    let mut inspector = HttpInspector::default();
    inspector.observe(&json!({"public":"ordinary"}), false);
    assert_eq!(inspector.credential_revision(), 0);
    inspector.observe_named("Authorization", &json!("Bearer abc"), false);
    let first = inspector.credential_revision();
    assert!(first > 0);
    inspector.observe_named("Authorization", &json!("Bearer abc"), false);
    assert_eq!(inspector.credential_revision(), first);
    inspector.0.url("https://username:new-private@example.test");
    assert!(inspector.credential_revision() > first);
    let last = inspector.credential_revision();
    inspector.0.url("https://username:new-private@example.test");
    assert_eq!(inspector.credential_revision(), last);
}
