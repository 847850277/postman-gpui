use super::*;

macro_rules! seed {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../corpus/json_path_differential/",
            $name,
            ".txt"
        ))
    };
}

#[test]
fn resolver_sees_the_original_then_the_sibling_without_reordering_arrays() {
    let mut fixtures = Vec::new();
    check(seed!("nested"), |path, fixture| {
        assert_eq!(path.source(), "$[1].items[2].id");
        fixtures.push(fixture.clone());
        let observed = path.resolve(fixture);
        assert_eq!(observed, Ok(&json!("hello")));
        observed
    });
    assert_eq!(
        fixtures,
        [
            json!([0, {"items": [0, 1, {"id": "hello"}, false]}, false]),
            json!([0, {"items": [0, 1, {"id": "hello"}, false], "other": true}, false]),
        ]
    );
}

#[test]
#[should_panic(expected = "transformation=add sibling")]
fn comparison_catches_a_wrong_answer_on_the_second_call() {
    let mut calls = 0;
    check(seed!("nested"), |path, fixture| {
        calls += 1;
        if calls == 2 {
            Ok(&Value::Null)
        } else {
            path.resolve(fixture)
        }
    });
}

#[test]
#[should_panic(expected = "observed=Ok(Null) input=\"missing/a\\r\\n\"")]
fn comparison_rejects_null_for_a_miss_and_reports_the_input() {
    check(b"missing/a\r\n", |_, _| Ok(&Value::Null));
}

#[test]
#[should_panic(expected = "expected=Ok(Null) observed=Err(")]
fn comparison_rejects_a_miss_for_a_present_null() {
    check(b"null/a", |_, _| {
        Err("JSONPath '$.a' did not resolve in the response".into())
    });
}

#[test]
#[should_panic(expected = "input=\"null/a\\n\" path=\"$.\"")]
fn compilation_failure_reports_the_input_even_if_rendering_is_wrong() {
    compile("null/a\n", "$.", &json!({"a": null}), &Ok(&Value::Null));
}

#[test]
fn an_absent_index_is_distinct_from_a_present_null() {
    for (data, expected) in [
        (seed!("null").as_slice(), Some(&Value::Null)),
        (seed!("missing_index").as_slice(), None),
    ] {
        let (_, segments, mut root) = generate(data).unwrap();
        assert_eq!(render(&segments), "$.茶.🍵[1]");
        assert_eq!(traverse(&root, &segments), expected);
        assert!(add_sibling(&mut root, &segments));
        assert_eq!(traverse(&root, &segments), expected);
        json_path_differential(data);
    }
}

#[test]
fn sibling_name_does_not_fill_a_missing_key() {
    let data = seed!("missing_key");
    let (_, segments, mut root) = generate(data).unwrap();
    assert_eq!(render(&segments), "$[2].other");
    assert!(add_sibling(&mut root, &segments));
    assert_eq!(root, json!([0, 1, {"extra": true}, false]));
    assert_eq!(traverse(&root, &segments), None);
    json_path_differential(data);
}

#[test]
fn key_and_index_segments_can_both_be_numeric() {
    let data = seed!("numeric_key");
    let (_, segments, root) = generate(data).unwrap();
    assert_eq!(render(&segments), "$.0[0]");
    assert_eq!(traverse(&root, &segments), Some(&json!({"id":42})));
    json_path_differential(data);
}

#[test]
fn wrong_containers_and_missing_intermediate_nodes_do_not_resolve() {
    for (data, source, fixture) in [
        (seed!("key_on_array").as_slice(), "$.0", json!(["a"])),
        (seed!("index_on_object"), "$[0]", json!({"0": "a"})),
        (seed!("missing_parent"), "$.a.b", json!({})),
        (b"missing/#1//b", "$[1].b", json!([0])),
        (b"null/a//b", "$.a.b", json!({"a": null})),
        (b"text/a//#0", "$.a[0]", json!({"a": "text"})),
        (b"text//a", "$.a", json!("text")),
        (b"null//#0", "$[0]", Value::Null),
    ] {
        let (_, segments, root) = generate(data).unwrap();
        assert_eq!(render(&segments), source);
        assert_eq!(root, fixture);
        assert_eq!(traverse(&root, &segments), None);
        json_path_differential(data);
    }
}

#[test]
fn query_only_segments_can_still_select_an_existing_value() {
    let data = b"object//id";
    let (_, segments, root) = generate(data).unwrap();
    assert_eq!(traverse(&root, &segments), Some(&json!(42)));
    json_path_differential(data);
}

#[test]
fn sibling_requires_an_existing_parent_object_and_a_fresh_name() {
    for data in [
        seed!("root").as_slice(),
        b"object/#0/#7",
        b"missing/#0",
        b"missing/#0//a",
        b"null/#0//a",
        b"text//a",
        seed!("key_on_array"),
        b"numeric_object//#0/a",
    ] {
        let (_, segments, mut root) = generate(data).unwrap();
        let original = root.clone();
        assert!(!add_sibling(&mut root, &segments));
        assert_eq!(root, original);
        json_path_differential(data);
    }
    for key in ["a", "other"] {
        let original = json!({"other": 1, "extra": 2});
        let mut root = original.clone();
        assert!(!add_sibling(&mut root, &[Segment::Key(key)]));
        assert_eq!(root, original);
    }
}

#[test]
fn query_suffix_must_be_nonempty_and_share_the_segment_limit() {
    for data in ["missing//a", "x/a//", "x///a", "x/a//b//c", "x/a//#8"] {
        assert!(generate(data.as_bytes()).is_none(), "{data}");
    }
    let deepest = format!("v/a/{}", "/#7".repeat(MAX_SEGMENTS - 1));
    assert!(generate(deepest.as_bytes()).is_some());
    assert!(generate(format!("{deepest}/k").as_bytes()).is_none());
}

#[test]
fn unsupported_keys_indices_and_oversized_inputs_are_rejected() {
    for data in [
        "missing", "x/", "x/a.b", "x/*", "x/a[b]", "x/?", "x/#8", "x/#-1", "x/#+1", "x/#",
    ] {
        assert!(generate(data.as_bytes()).is_none(), "{data}");
    }
    let deepest = format!("v{}", "/#7".repeat(MAX_SEGMENTS));
    assert!(generate(deepest.as_bytes()).is_some());
    assert!(generate(format!("{deepest}/k").as_bytes()).is_none());
    let longest = format!("/{}", "a".repeat(255));
    let (_, segments, _) = generate(longest.as_bytes()).unwrap();
    assert_eq!(render(&segments).len(), 257);
    assert!(generate(&[b'x'; 257]).is_none());
}
