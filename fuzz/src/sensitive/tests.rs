use super::*;

#[test]
fn synthetic_cases() {
    for case in [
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
