use super::*;
use crate::app::postman_app::flows::document::HttpDraft;

#[cfg(unix)]
#[test]
fn save_preserves_existing_file_modes_and_new_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flow.http.yml");
    write(&path, b"old", None).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    for mode in [0o644, 0o640, 0o660, 0o600] {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        write(&path, b"new", Some(&fs::read(&path).unwrap())).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            mode
        );
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }
}

#[test]
fn native_round_trips_preserve_catalog_loops_and_json_values() {
    let dir = tempfile::tempdir().unwrap();
    for (ix, text) in [
        include_str!(
            "../../../../../../crates/postman-flow/examples/flows/httpbingo_catalog.http.yml"
        ),
        include_str!(
            "../../../../../../crates/postman-flow/examples/flows/httpbingo_loops.http.yml"
        ),
        include_str!(
            "../../../../../../crates/postman-flow/examples/flows/httpbingo_json_values.http.yml"
        ),
    ]
    .iter()
    .enumerate()
    {
        let document = Snapshot::parse(text).unwrap();
        let path = dir.path().join(format!("{ix}.http.yml"));
        let bytes = encode(&document).unwrap();
        write(&path, &bytes, None).unwrap();
        let loaded = open(&path).unwrap();
        assert_eq!(loaded.document, document);
        assert_eq!(loaded.bytes, bytes);
        assert!(document.compile(&Default::default()).is_ok());
    }
}
#[test]
fn conflicts_failed_replacement_and_readonly_files_preserve_previous_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flow.http.yml");
    fs::write(&path, "old").unwrap();
    assert!(
        matches!(write(&path, b"new", None), Err(WriteError::Conflict(Some(bytes))) if bytes == b"old")
    );
    assert!(matches!(
        write(&path, b"new", Some(b"stale")),
        Err(WriteError::Conflict(_))
    ));
    assert!(replace(&path, b"new", || Err(WriteError::Failed(
        "injected replacement failure".into()
    )))
    .is_err());
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    write(&path, b"new", Some(b"old")).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"new");
    let permissions = fs::metadata(&path).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    assert!(matches!(
        write(&path, b"lost", Some(b"new")),
        Err(WriteError::Failed(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"new");
    fs::set_permissions(&path, permissions).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        write(&path, b"new", Some(b"old")),
        Err(WriteError::Conflict(None))
    ));
    assert!(write(&dir.path().join("missing/file.http.yml"), b"new", None).is_err());
}
#[test]
fn bounded_open_and_recent_index_fail_without_rewriting_sources() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flow.http.yml");
    for text in [
        b"invalid yaml: [".as_slice(),
        b"version: 999\nflow: {}",
        &[0xff, 0xfe],
    ] {
        fs::write(&path, text).unwrap();
        assert!(open(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), text);
    }
    fs::write(&path, vec![b'x'; MAX_DOCUMENT as usize + 1]).unwrap();
    assert!(open(&path).is_err());
    let too_large = Snapshot::HttpV2(HttpDraft::new("x".repeat(MAX_DOCUMENT as usize)));
    assert!(
        encode(&too_large).is_err(),
        "Save cannot write a file that Open rejects for size"
    );
    assert!(open(dir.path()).is_err());
    let index = dir.path().join("recent.json");
    let mut recent = load_recent(&index).unwrap();
    remember(&mut recent, path.clone(), "Original".into());
    remember(&mut recent, path.clone(), "Updated".into());
    save_recent(&index, &recent).unwrap();
    assert_eq!(load_recent(&index).unwrap(), recent);
    assert_eq!(recent.len(), 1);
    save_recent(&index, &[recent[0].clone(), recent[0].clone()]).unwrap();
    assert!(load_recent(&index).is_err());
    fs::write(&index, b"broken index").unwrap();
    assert!(load_recent(&index).is_err());
    assert_eq!(fs::read(&index).unwrap(), b"broken index");
}

#[test]
fn moving_yaml_preserves_file_expressions_without_reading_body_files() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("another-directory");
    fs::create_dir(&target).unwrap();
    let mut doc = Snapshot::HttpV2(
        Snapshot::parse(include_str!(
            "../../../../../../crates/postman-flow/examples/flows/httpbingo_minimal.http.yml"
        ))
        .unwrap()
        .flow()
        .clone(),
    );
    let request = &mut doc.editable_flow().unwrap().steps[0].request;
    request.body = postman_flow::BodyTemplate::File(postman_flow::TextTemplate::literal(
        "body-that-does-not-exist.bin",
    ));
    let bytes = encode(&doc).unwrap();
    for path in [
        dir.path().join("original.http.yml"),
        target.join("moved.http.yml"),
    ] {
        write(&path, &bytes, None).unwrap();
        assert_eq!(open(&path).unwrap().document, doc);
    }
    assert!(!dir.path().join("body-that-does-not-exist.bin").exists());
}

#[test]
fn source_selection_explains_yaml_and_keeps_parser_details_for_broken_documents() {
    let dir = tempfile::tempdir().unwrap();
    let source =
        include_str!("../../../../../../crates/postman-flow/examples/httpbingo_multi_hop_chain.rs");
    let path = dir.path().join("httpbingo_multi_hop_chain.rs");
    fs::write(&path, source).unwrap();
    let error = open(&path).err().unwrap();
    assert!(error.contains("Rust source"), "{error}");
    assert!(error.contains("Flow YAML"), "{error}");
    assert!(error.contains("examples/flows/"), "{error}");
    assert_eq!(fs::read_to_string(&path).unwrap(), source);

    let malformed = "schema_version: 2\nflow:\n  name: [\n";
    let diagnostic = Snapshot::parse(malformed).unwrap_err().to_string();
    fs::write(&path, malformed).unwrap();
    assert!(open(&path).err().unwrap().contains(&diagnostic));
    // The suffix is a hint, never a filter: valid documents still open below.
    let yaml = dir.path().join("broken.yaml");
    fs::write(&yaml, malformed).unwrap();
    let error = open(&yaml).err().unwrap();
    assert!(error.contains("Flow YAML"), "{error}");
    assert!(error.contains(&diagnostic), "{error}");
    assert_eq!(fs::read_to_string(&yaml).unwrap(), malformed);
}

#[test]
fn matching_multi_hop_yaml_opens_with_every_previously_supported_filename() {
    let dir = tempfile::tempdir().unwrap();
    let text = include_str!(
        "../../../../../../crates/postman-flow/examples/flows/httpbingo_multi_hop.http.yml"
    );
    let expected = Snapshot::parse(text).unwrap();
    for name in [
        "flow.http.yml",
        "flow.yml",
        "flow.yaml",
        "flow",
        "flow.backup",
        "flow.rs",
    ] {
        let path = dir.path().join(name);
        fs::write(&path, text).unwrap();
        assert_eq!(open(&path).unwrap().document, expected);
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}

#[test]
fn suffixes_preserve_both_source_and_native_documents() {
    let dir = tempfile::tempdir().unwrap();
    let source = Snapshot::parse(include_str!(
        "../../../../../../crates/postman-flow/examples/flows/httpbingo_minimal.http.yml"
    ))
    .unwrap();
    let native = Snapshot::HttpV2(HttpDraft::new("Empty"));
    for (index, document) in [source, native].into_iter().enumerate() {
        let bytes = encode(&document).unwrap();
        for suffix in [
            ".flow.yml",
            ".flow.yaml",
            ".http.yml",
            ".http.yaml",
            ".yml",
            ".yaml",
            "",
        ] {
            let path = dir.path().join(format!("draft-{index}{suffix}"));
            write(&path, &bytes, None).unwrap();
            let loaded = open(&path).unwrap();
            assert_eq!(loaded.document, document);
            assert_eq!(loaded.bytes, bytes);
            assert_eq!(encode(&loaded.document).unwrap(), bytes);
        }
    }
}

#[test]
fn oversized_native_drafts_cannot_overwrite_a_reopenable_file() {
    let doc = Snapshot::HttpV2(HttpDraft::new("x".repeat(MAX_DOCUMENT as usize)));
    assert!(encode(&doc).is_err());
}

#[test]
fn bom_prefixed_files_preserve_unicode_source_ranges() {
    use crate::{app::postman_app::flows::model::StepEdit, models::HttpMethod};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unicode.flow.yml");
    let step = "{id: fetch, kind: http, method: GET, url: 'https://example.test'}";
    let other = step.replace("fetch", "other");
    for steps in [
        format!("[{step}]"),
        format!("\n    # 🦀\n    - {step}\n    # 🦀\n    - {other}"),
    ] {
        let text = format!("schema_version: 2\nflow:\n  name: 流程\n  steps: {steps}\n");
        let yaml = format!("\u{feff}{text}");
        fs::write(&path, &yaml).unwrap();
        let loaded = open(&path).unwrap();
        assert_eq!(loaded.bytes, yaml.as_bytes());
        let mut doc = loaded.document;
        assert_eq!(doc.flow().name, "流程");
        assert_eq!(doc.flow().steps[0].id, "fetch");
        doc.edit_raw("fetch", &StepEdit::Method(HttpMethod::POST))
            .unwrap();
        assert_eq!(
            doc.yaml().unwrap(),
            yaml.replacen("method: GET", "method: \"POST\"", 1)
        );
        doc.compile(&Default::default()).unwrap();
    }
}
