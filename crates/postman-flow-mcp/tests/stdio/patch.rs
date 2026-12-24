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

#[test]
fn file_aliases_block_preview_and_rechecked_apply() {
    let (root, mut host) = setup();
    let target = root.path().join("steps.yml");
    let alias = root.path().join("second.yml");
    let entry = ENTRY.replace(
        "include: steps.yml\n      prefix:",
        "include: second.yml\n      prefix:",
    );
    fs::write(root.path().join("entry.flow.yml"), &entry).unwrap();
    fs::write(&alias, STEPS).unwrap();
    let args = patch(&read(&mut host));
    // Independent files with equal content are distinct. Change only identity.
    let preview = metadata(&mut host, "patch_flow", args.clone());
    fs::remove_file(&alias).unwrap();
    fs::hard_link(&target, &alias).unwrap();
    denied(&mut host, "patch_flow", args.clone());
    denied(&mut host, "patch_flow", approved(args, &preview));
    assert_eq!(fs::read_to_string(&target).unwrap(), STEPS);
    assert_eq!(fs::read_to_string(&alias).unwrap(), STEPS);
    if root.path().join("STEPS.yml").exists() {
        fs::write(
            root.path().join("entry.flow.yml"),
            entry.replace("second.yml", "STEPS.yml"),
        )
        .unwrap();
        let info = read(&mut host);
        assert_eq!(info["valid"], true);
        denied(&mut host, "patch_flow", patch(&info));
    }
    host.finish();
}

#[cfg(unix)]
#[test]
fn replacing_a_fragment_preserves_its_access_mode() {
    use std::os::unix::fs::PermissionsExt;
    let (root, mut host) = setup();
    let file = root.path().join("steps.yml");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    let args = patch(&read(&mut host));
    let preview = metadata(&mut host, "patch_flow", args.clone());
    metadata(&mut host, "patch_flow", approved(args, &preview));
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o644
    );
    host.finish();
}

#[test]
fn nested_fragment_preview_reports_each_distinct_outer_use() {
    let (root, mut host) = setup();
    fs::write(
        root.path().join("entry.flow.yml"),
        ENTRY.replace("steps.yml", "wrapper.yml"),
    )
    .unwrap();
    fs::write(
        root.path().join("wrapper.yml"),
        "flow: {steps: [{include: middle.yml, prefix: inner}]}",
    )
    .unwrap();
    fs::write(
        root.path().join("middle.yml"),
        "flow: {steps: [{include: steps.yml}]}",
    )
    .unwrap();
    let info = read(&mut host);
    assert_eq!(info["valid"], true, "{info}");
    let args = patch(&info);
    let preview = metadata(&mut host, "patch_flow", args.clone());
    let uses = preview["affected_uses"].as_array().unwrap();
    assert_eq!(uses.len(), 2);
    assert_ne!(uses[0], uses[1]);
    for (i, site) in uses.iter().enumerate() {
        assert_eq!(site["location"]["file"], "middle.yml");
        let chain = site["ancestors"].as_array().unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0]["location"]["file"], "entry.flow.yml");
        assert_eq!(chain[0]["location"]["field"], format!("flow.steps[{i}]"));
        assert_eq!(chain[1]["prefix"], "inner");
        assert_eq!(chain[1]["location"]["file"], "wrapper.yml");
    }
    assert!(uses[0]["ancestors"][0]["prefix"].is_null());
    assert_eq!(uses[1]["ancestors"][0]["prefix"], "again");
    let result = metadata(&mut host, "patch_flow", approved(args, &preview));
    assert_eq!(result["affected_uses"], preview["affected_uses"]);
    assert_eq!(result["revision"], read(&mut host)["revision"]);
    host.finish();
}

#[cfg(unix)]
#[test]
fn publishing_respects_a_workspace_lock_held_by_another_process() {
    let (root, mut host) = setup();
    let args = patch(&read(&mut host));
    let lock = fs::File::open(root.path()).unwrap();
    lock.lock().unwrap();
    // Preview remains read-only while the parent process owns the lock.
    let preview = metadata(&mut host, "patch_flow", args.clone());
    let apply = approved(args, &preview);
    denied(&mut host, "patch_flow", apply.clone());
    check_files(&root, COMMON, STEPS);
    drop(lock);
    metadata(&mut host, "patch_flow", apply);
    host.finish();
}

#[test]
fn independent_mcp_processes_cannot_both_publish_from_one_revision() {
    let (root, mut first) = setup();
    let mut second = Host::start(&mut command(root.path()));
    let first_args = patch(&read(&mut first));
    let mut second_args = first_args.clone();
    second_args["operations"][0]["value"] = json!(202);
    let a = metadata(&mut first, "patch_flow", first_args.clone());
    let b = metadata(&mut second, "patch_flow", second_args.clone());
    let barrier = std::sync::Barrier::new(2);
    let apply = |host: &mut Host, args: Value| {
        barrier.wait();
        host.call("tools/call", json!({"name":"patch_flow","arguments":args}))
    };
    let (left, right) = std::thread::scope(|scope| {
        let a = scope.spawn(|| apply(&mut first, approved(first_args, &a)));
        let b = scope.spawn(|| apply(&mut second, approved(second_args, &b)));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_ne!(left["isError"], right["isError"], "{left} {right}");
    let saved = if left["isError"] == false {
        left
    } else {
        right
    };
    assert_eq!(saved["structuredContent"]["applied"], true);
    assert_eq!(
        saved["structuredContent"]["revision"],
        read(&mut first)["revision"]
    );
    first.finish();
    second.finish();
}
