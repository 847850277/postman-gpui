use super::*;
use workspace::{command, denied, metadata};

const ENTRY: &str = "# entry\nschema_version: 2\nincludes: common.yml\nflow:\n  name: 双重检查\n  steps:\n    - include: steps.yml\n    - include: steps.yml\n      prefix: again # preserve\n";
const STEPS: &str = "# CANARY_COMMENT\r\nflow:\r\n  steps:\r\n    - id: check\r\n      kind: http\r\n      method: GET\r\n      url: https://example.invalid/CANARY_VALUE\r\n      checks: [{kind: status, equals: 200}] # 状态码\r\n";
const COMMON: &str = "flow: {inputs: [{name: note, default: CANARY_DEFAULT}]}\n";

fn setup() -> (tempfile::TempDir, Host) {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in [
        ("entry.flow.yml", ENTRY),
        ("steps.yml", STEPS),
        ("common.yml", COMMON),
    ] {
        fs::write(root.path().join(path), text).unwrap();
    }
    let host = Host::start(&mut command(root.path()));
    (root, host)
}

fn read(host: &mut Host) -> Value {
    metadata(
        host,
        "read_flow",
        json!({"path":"entry.flow.yml","fragment":"steps.yml"}),
    )
}

fn patch(info: &Value) -> Value {
    let protocol = guide();
    let (_, workflow) = protocol
        .split_once("### Edit an existing split flow")
        .unwrap();
    json!({"path":info["path"],"source_path":info["source_path"],
        "revision":info["revision"],"source_revision":info["source_revision"],
        "operations": example_json(workflow)})
}

fn approved(mut args: Value, preview: &Value) -> Value {
    args["apply"] = json!(true);
    args["preview_revision"] = preview["preview_revision"].clone();
    args
}

fn check_files(root: &tempfile::TempDir, common: &str, steps: &str) {
    for (name, expected) in [
        ("entry.flow.yml", ENTRY),
        ("common.yml", common),
        ("steps.yml", steps),
    ] {
        assert_eq!(
            fs::read_to_string(root.path().join(name)).unwrap(),
            expected
        );
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
}

#[test]
fn documented_preview_rechecks_shared_imports_and_applies_only_reviewed_bytes() {
    let (root, mut host) = setup();
    let entry = metadata(&mut host, "read_flow", json!({"path":"entry.flow.yml"}));
    assert_eq!(entry["valid"], true, "{entry}");
    assert_eq!(entry["locations"][1]["file"], "steps.yml");
    assert_eq!(entry["locations"][1]["step_id"], "again_check");
    assert_eq!(entry["locations"][1]["source_field"], "flow.steps[0]");
    let info = read(&mut host);
    let args = patch(&info);
    let preview = metadata(&mut host, "patch_flow", args.clone());
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["revision"], info["revision"]);
    assert_eq!(preview["source_revision"], info["source_revision"]);
    assert_ne!(preview["revision"], preview["preview_revision"]);
    assert_eq!(
        preview["changes"],
        json!([{"op":"replace","field":"flow.steps[0].checks[0].equals"}])
    );
    assert_eq!(preview["affected_uses"].as_array().unwrap().len(), 2);
    assert_eq!(
        preview["affected_uses"][0]["location"]["field"],
        "flow.steps[0]"
    );
    assert_eq!(preview["affected_uses"][1]["prefix"], "again");
    assert_eq!(
        preview["affected_uses"][1]["location"]["field"],
        "flow.steps[1]"
    );
    check_files(&root, COMMON, STEPS);

    // An unrelated fragment changed after preview. The target file is identical.
    let concurrent = format!("{COMMON}# collaborator\n");
    fs::write(root.path().join("common.yml"), &concurrent).unwrap();
    denied(&mut host, "patch_flow", approved(args, &preview));
    check_files(&root, &concurrent, STEPS);
    let fresh = read(&mut host);
    assert_ne!(fresh["revision"], info["revision"]);
    assert_eq!(fresh["source_revision"], info["source_revision"]);
    let args = patch(&fresh);
    let preview = metadata(&mut host, "patch_flow", args.clone());
    let apply = approved(args, &preview);
    let saved = metadata(&mut host, "patch_flow", apply.clone());
    assert_eq!(saved["applied"], true);
    assert_eq!(saved["revision"], preview["preview_revision"]);
    let after = read(&mut host);
    assert_eq!(after["valid"], true);
    assert_eq!(saved["revision"], after["revision"]);
    assert_eq!(saved["source_revision"], after["source_revision"]);
    assert_ne!(saved["source_revision"], info["source_revision"]);
    denied(&mut host, "patch_flow", apply);
    check_files(&root, &concurrent, &STEPS.replace("200", "201"));
    host.finish();
}

#[test]
fn refuses_missing_ambiguous_uncompilable_and_unreviewed_edits_without_disclosure() {
    let (root, mut host) = setup();
    let info = read(&mut host);
    let args = patch(&info);
    let preview = metadata(&mut host, "patch_flow", args.clone());
    let apply = approved(args.clone(), &preview);
    for (key, bad) in [
        ("source_revision", "invalid"),
        ("source_path", "../steps.yml"),
        ("source_path", "unrelated.yml"),
        ("revision", "invalid"),
        ("preview_revision", "wrong"),
    ] {
        let mut invalid = apply.clone();
        invalid[key] = json!(bad);
        denied(&mut host, "patch_flow", invalid);
    }
    let mut direct = args.clone();
    direct["apply"] = json!(true);
    denied(&mut host, "patch_flow", direct);
    for ops in [
        json!([]),
        json!(vec![args["operations"][0].clone(); 17]),
        json!([{"op":"replace","field":"flow.steps[0].url","value":"x".repeat(65536)}]),
        json!([{"op":"replace","field":"flow.steps[1].id","value":"CANARY_EXPANDED"}]),
        json!([{"op":"replace","field":"flow.steps[0].kind","value":"CANARY_INVALID"}]),
        json!([{"op":"replace","field":"flow.steps[0].url","value":{"input":"CANARY_MISSING"}}]),
        json!([{"op":"insert_step","field":"flow.steps[0]","step":{"id":"check","kind":"iteration_outcome"}}]),
        json!([args["operations"][0],{"op":"remove_step","field":"flow.steps[99]"}]),
    ] {
        let mut invalid = args.clone();
        invalid["operations"] = ops;
        denied(&mut host, "patch_flow", invalid);
    }
    let mut changed = apply;
    changed["operations"][0]["value"] = json!(202);
    denied(&mut host, "patch_flow", changed);
    let entry = metadata(&mut host, "read_flow", json!({"path":"entry.flow.yml"}));
    let mut invalid = patch(&entry);
    invalid["operations"][0]["field"] = json!("flow.steps[1].prefix");
    denied(&mut host, "patch_flow", invalid);
    check_files(&root, COMMON, STEPS);
    host.finish();
}

#[test]
fn applies_ordered_step_edits_and_keeps_the_include_directives() {
    let (root, mut host) = setup();
    let info = metadata(&mut host, "read_flow", json!({"path":"entry.flow.yml"}));
    let mut args = patch(&info);
    args["operations"] = json!([
        {"op":"insert_step","field":"flow.steps[0]","step":{"id":"status","kind":"iteration_outcome"}},
        {"op":"insert_step","field":"flow.steps[1]","step":{"id":"temp","kind":"iteration_outcome"}},
        {"op":"remove_step","field":"flow.steps[1]"}
    ]);
    let preview = metadata(&mut host, "patch_flow", args.clone());
    check_files(&root, COMMON, STEPS);
    let applied = metadata(&mut host, "patch_flow", approved(args, &preview));
    assert_eq!(applied["applied"], true);
    let entry = fs::read_to_string(root.path().join("entry.flow.yml")).unwrap();
    assert_eq!(
        entry
            .lines()
            .filter(|line| !line.contains("iteration_outcome"))
            .collect::<Vec<_>>(),
        ENTRY.lines().collect::<Vec<_>>()
    );
    assert_eq!(
        fs::read_to_string(root.path().join("steps.yml")).unwrap(),
        STEPS
    );
    let after = read(&mut host);
    assert_eq!(after["locations"][0]["step_id"], "status");
    assert_eq!(after["locations"][2]["step_id"], "again_check");
    host.finish();
}

#[test]
fn rejected_publication_cleans_the_stage_and_preserves_every_source() {
    let (root, mut host) = setup();
    let args = patch(&read(&mut host));
    let preview = metadata(&mut host, "patch_flow", args.clone());
    let file = root.path().join("steps.yml");
    let original = fs::metadata(&file).unwrap().permissions();
    let mut perms = original.clone();
    perms.set_readonly(true);
    fs::set_permissions(&file, perms).unwrap();
    denied(&mut host, "patch_flow", approved(args, &preview));
    fs::set_permissions(file, original).unwrap();
    check_files(&root, COMMON, STEPS);
    host.finish();
}

#[test]
fn repairs_invalid_legacy_binding_after_full_in_memory_validation() {
    let root = tempfile::tempdir().unwrap();
    let entry = "schema_version: 1\nflow:\n  name: legacy\n  inputs: [{name: host, default: 'https://example.invalid/CANARY_HOST'}]\n  steps:\n    - id: check\n      request: {kind: http, method: GET, url: {input: missing}} # keep\n";
    let file = root.path().join("legacy.http.yaml");
    fs::write(&file, entry).unwrap();
    let mut host = Host::start(&mut command(root.path()));
    let info = metadata(&mut host, "read_flow", json!({"path":"legacy.http.yaml"}));
    assert_eq!(info["valid"], false);
    assert!(info["revision"].is_string());
    let mut args = patch(&info);
    args["operations"] =
        json!([{"op":"replace","field":"flow.steps[0].request.url.input","value":"host"}]);
    let preview = metadata(&mut host, "patch_flow", args.clone());
    assert_eq!(fs::read_to_string(&file).unwrap(), entry);
    metadata(&mut host, "patch_flow", approved(args, &preview));
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        entry.replace("missing", "\"host\"")
    );
    assert_eq!(
        metadata(&mut host, "read_flow", json!({"path":"legacy.http.yaml"}))["valid"],
        true
    );
    host.finish();
}

#[test]
fn incomplete_import_or_changed_destination_blocks_apply() {
    let (root, mut host) = setup();
    let args = patch(&read(&mut host));
    let preview = metadata(&mut host, "patch_flow", args.clone());
    let apply = approved(args, &preview);
    let steps = root.path().join("steps.yml");
    let concurrent = format!("# another edit\n{STEPS}");
    fs::write(&steps, &concurrent).unwrap();
    denied(&mut host, "patch_flow", apply.clone());
    check_files(&root, COMMON, &concurrent);
    fs::write(&steps, STEPS).unwrap();
    fs::remove_file(root.path().join("common.yml")).unwrap();
    denied(&mut host, "patch_flow", apply);
    assert!(!root.path().join("common.yml").exists());
    assert_eq!(fs::read_to_string(steps).unwrap(), STEPS);
    assert_eq!(
        fs::read_to_string(root.path().join("entry.flow.yml")).unwrap(),
        ENTRY
    );
    host.finish();
}
