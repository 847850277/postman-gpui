use super::*;

#[test]
fn synthetic_cases() {
    for case in [
        "alias",
        "credential",
        "export_assert",
        "public",
        "profile",
        "expectation",
        "assert",
        "empty",
        "missing",
        "partial",
        "projection",
        "nested",
    ] {
        for payload in ["0x", "5", ":茶", "?\t\r\\'"] {
            sensitive_values(format!("{case}\n{payload}").as_bytes());
        }
    }
}

#[test]
fn replay_sensitive_seeds() {
    macro_rules! seed {
        ($name:literal) => {
            include_bytes!(concat!("../../corpus/sensitive_values/", $name, ".txt")).as_slice()
        };
    }
    for data in [
        seed!("alias"),
        seed!("credential"),
        seed!("export_assert"),
        seed!("assert"),
        seed!("empty"),
        seed!("expectation"),
        seed!("missing"),
        seed!("nested"),
        seed!("partial"),
        seed!("profile"),
        seed!("projection"),
        seed!("public"),
        seed!("typed"),
    ] {
        assert!(data.len() <= LIMIT);
        sensitive_values(data);
    }
    sensitive_values(&[b'x'; LIMIT + 1]);
}

#[test]
#[should_panic(expected = "synthetic sensitive value escaped")]
fn catches_raw_echo_in_an_otherwise_public_event() {
    sanitized(&json!({"label":PUBLIC, "event":[CANARY]}).to_string());
}

#[test]
#[should_panic(expected = "derived value lost sensitivity")]
fn catches_loss_of_taint_even_without_a_canary_in_the_result() {
    private(&FlowValue::from(PUBLIC));
}

// Simulate regressions at the boundary between the adapter and the fuzz checks.
fn check_modified_projection(alias: bool, change: impl FnOnce(&mut common_flow::FlowOutputs)) {
    let (case, text) = if alias {
        ("alias", CANARY)
    } else {
        ("public", PUBLIC)
    };
    let mark = |v: FlowValue| if alias { v.sensitive() } else { v };
    let cell = mark(FlowValue::from(text));
    let mut outputs = common_flow::FlowOutputs::from([
        ("scalar".into(), cell.clone()),
        (
            "first_row".into(),
            mark(FlowValue::from_json(json!({"item":text}))),
        ),
        (
            "rows".into(),
            mark(FlowValue::from_json(json!([{"item":text}]))),
        ),
        ("row_count".into(), FlowValue::from(1_i64)),
        ("affected_rows".into(), FlowValue::from(0_i64)),
        ("protected".into(), cell.clone()),
        ("derived".into(), cell),
    ]);
    let projection = sql_flow::Projection::Cell {
        row: 0,
        column: "item".into(),
    };
    sql::check_outputs(&outputs, case, &json!(text), &projection);
    change(&mut outputs);
    sql::check_outputs(&outputs, case, &json!(text), &projection);
}

#[test]
#[should_panic(expected = "missing SQL output derived")]
fn detects_missing_projection() {
    check_modified_projection(true, |outputs| {
        outputs.remove("derived");
    });
}

#[test]
#[should_panic(expected = "unexpectedly private SQL output derived")]
fn detects_over_redacted_public_projection() {
    check_modified_projection(false, |outputs| {
        outputs.insert("derived".into(), FlowValue::from(PUBLIC).sensitive());
    });
}

#[test]
#[should_panic(expected = "wrong raw SQL output protected")]
fn detects_discarded_private_value() {
    check_modified_projection(true, |outputs| {
        outputs.insert("protected".into(), FlowValue::null().sensitive());
    });
}
