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
fn sibling_in_an_array_element_preserves_the_selected_value_and_order() {
    let data = seed!("nested");
    let (segments, mut root) = generate(data).unwrap();
    assert_eq!(render(&segments), "$[1].items[2].id");
    assert_eq!(
        root,
        json!([0, {"items": [0, 1, {"id": "hello"}, false]}, false])
    );
    assert!(add_sibling(&mut root, &segments));
    assert_eq!(
        root,
        json!([0, {"items": [0, 1, {"id": "hello"}, false], "other": true}, false])
    );
    assert_eq!(traverse(&root, &segments), Some(&json!("hello")));
    json_path_differential(data);
}

#[test]
fn an_absent_index_is_distinct_from_a_present_null() {
    for (data, expected) in [
        (seed!("null").as_slice(), Some(&Value::Null)),
        (seed!("missing_index").as_slice(), None),
    ] {
        let (segments, mut root) = generate(data).unwrap();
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
    let (segments, mut root) = generate(data).unwrap();
    assert_eq!(render(&segments), "$[2].other");
    assert!(add_sibling(&mut root, &segments));
    assert_eq!(root, json!([0, 1, {"extra": true}, false]));
    assert_eq!(traverse(&root, &segments), None);
    json_path_differential(data);
}

#[test]
fn key_and_index_segments_can_both_be_numeric() {
    let data = seed!("numeric_key");
    let (segments, root) = generate(data).unwrap();
    assert_eq!(render(&segments), "$.0[0]");
    assert_eq!(traverse(&root, &segments), Some(&json!({"id":42})));
    json_path_differential(data);
}

#[test]
fn do_not_change_a_selected_object_or_an_array_only_path() {
    for data in [seed!("root").as_slice(), b"object/#0/#7", b"missing/#0"] {
        let (segments, mut root) = generate(data).unwrap();
        assert!(!add_sibling(&mut root, &segments));
        json_path_differential(data);
    }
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
    let (segments, _) = generate(longest.as_bytes()).unwrap();
    assert_eq!(render(&segments).len(), 257);
    assert!(generate(&[b'x'; 257]).is_none());
}
