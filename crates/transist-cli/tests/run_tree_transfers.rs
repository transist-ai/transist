// SPDX-License-Identifier: MPL-2.0

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use transist_core::{KernelRunSnapshot, PersistedRunRecord};

#[path = "run_tree_transfers/managed_egress.rs"]
mod managed_egress;
#[path = "../../../tests/support/mod.rs"]
mod runtime_test_support;
mod support;

const SENTINEL: &str = "synthetic-secret-never-print";

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    edit(&mut value);
    write_json(path, &value);
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn run(home: &Path, id: &str, parent: Option<&Path>) -> PathBuf {
    let relative = match parent {
        Some(root) => root
            .strip_prefix(home.join("runs"))
            .unwrap()
            .join("contained_runs")
            .join(format!("run_{id}")),
        None => PathBuf::from(format!("run_{id}")),
    };
    let root = home.join("runs").join(&relative);
    write_json(
        &home.join(format!("runs/_index/run_{id}.json")),
        &json!({
            "schema":"transist.run_locator.v1", "run_id":id, "root_run_id":"root",
            "parent_run_id":parent.map(|_| "root"), "relative_path":relative
        }),
    );
    let recipe = json!({
        "schema":"transist.recipe.v1", "workflow":{"id":"wf","version":"v1"},
        "steps":[
            {"id":"child","execution":{"kind":"subflow","recipe":{
                "schema":"transist.recipe.v1","workflow":{"id":"wf","version":"v1"}
            }}},
            {"id":"step","execution":{"kind":"control","primitive":"noop"}}
        ]
    });
    let bytes = serde_json::to_vec(&recipe).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("recipe.yaml"), &bytes).unwrap();
    let mut state = json!(PersistedRunRecord::from_snapshot(
        KernelRunSnapshot::new(id, "wf", "v1", &["child".into(), "step".into()]),
        None,
        None,
        BTreeMap::new(),
        0,
        1,
        1,
    ));
    state["status"] = json!("success");
    state["trusted_execution_mode"] = json!(true);
    state["recipe_snapshot"] = json!({
        "path":"recipe.yaml",
        "sha256":sha256(&bytes)
    });
    if parent.is_some() {
        state["lineage"] = json!({
            "mode":"fresh", "root_run_id":"root",
            "parent_run_id":"root", "parent_step_id":"child"
        });
    }
    write_json(&root.join("state.json"), &state);
    write_json(
        &root.join("provenance.json"),
        &json!({
            "schema":"transist.run_provenance.v1", "run_id":id,
            "workflow_id":"wf", "workflow_version":"v1",
            "workflow_signature_verified":true, "workflow_trust_decision":"verified",
            "trusted_execution_mode":true, "local_only_mode":false,
            "policy_decision":{"allowed":true,"mode":"trusted_execution"},
            "decision":"allowed", "created_at_ms":1, "finalized_at_ms":2,
            "external_transfer_summary":{"count":0,"external_transfers":[]}
        }),
    );
    root
}

fn transfer(root: &Path, n: u32, provider: &str) {
    write_json(
        &root.join(format!("step_executions/step/execution_{n:03}.json")),
        &json!({"run_id":"child", "step_id":"step", "execution":n, "status":"success"}),
    );
    edit_json(&root.join("state.json"), |state| {
        state["steps"]["step"]["executions"] = json!(n);
        state["executions"]["step"] = json!(n);
    });
    let relative =
        format!("artifacts/step/execution_{n:03}/evidence/transist_external_transfer_{n}.json");
    write_json(
        &root.join(&relative),
        &json!({
            "schema":"transist.external_transfer.v1", "run_id":"child", "step_id":"step",
            "execution":n, "timestamp_ms":1, "adapter_kind":"process",
            "provider":provider, "provider_kind":"external", "redaction_applied":false,
            "policy_decision":{"allowed":true,"mode":"trusted_execution"}
        }),
    );
    edit_json(&root.join("provenance.json"), |provenance| {
        let ledger = &mut provenance["external_transfer_summary"];
        ledger["external_transfers"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "step_id":"step", "evidence_path":relative, "adapter_kind":"process",
                "provider":provider, "provider_kind":"external", "timestamp_ms":1
            }));
        ledger["count"] = json!(ledger["external_transfers"].as_array().unwrap().len());
    });
}

fn cli(home: &Path, workspace: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_transist"))
        .current_dir(workspace)
        .env("HOME", workspace)
        .env("XDG_CONFIG_HOME", workspace)
        .arg("--home")
        .arg(home)
        .args(args)
        .output()
        .unwrap()
}

fn success(home: &Path, workspace: &Path, args: &[&str]) -> String {
    let output = cli(home, workspace, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains(SENTINEL), "{args:?} leaked a sentinel");
    assert!(
        !text.contains(home.to_str().unwrap()),
        "{args:?} exposed home"
    );
    text
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, path: &Path, files: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            assert!(!entry.file_type().unwrap().is_symlink());
            if path.is_dir() {
                files.insert(path.strip_prefix(root).unwrap().to_path_buf(), None);
                visit(root, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    Some(fs::read(path).unwrap()),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    visit(root, root, &mut files);
    files
}

#[test]
fn execution_policy_drift_history_survives_revoked_grants_and_removed_plugin() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path();
    runtime_test_support::init_repo(workspace);
    runtime_test_support::install_fixture_local_process_plugin(workspace);
    let flow = runtime_test_support::write_flow(
        workspace,
        "drift.yaml",
        r#"schema: transist.flow.v1
id: policy_drift
version: v1
plugins: {fixture.local: 1.0.0}
steps:
  - id: invoke
    uses: process:fixture.local/emit
    with: {}
"#,
    );
    runtime_test_support::compile_prepare(
        workspace,
        &flow,
        "policy_drift@v1",
        "root",
        BTreeMap::new(),
    );
    let ctx = transist::TransistContext::repo_local(workspace);
    assert_eq!(ctx.run_started_run("root").unwrap().status, "success");
    let home = transist::repo_local_home_dir(workspace);
    let config = home.join("config.yaml");
    fs::write(
        &config,
        "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n  allow:\n    plugin_grants: [{plugin: fixture.local@1.0.0, actions: [emit]}]\n",
    )
    .unwrap();
    let args = ["runs", "show", "root", "--execution-policy"];
    let before = cli(&home, workspace, &args);
    assert!(
        before.status.success(),
        "{}",
        String::from_utf8_lossy(&before.stderr)
    );
    let report: Value = serde_json::from_slice(&before.stdout).unwrap();
    assert_eq!(report["runs"][0]["steps"][0]["step_path"], "invoke");
    assert_eq!(
        report["runs"][0]["steps"][0]["attempts"][0]["status"],
        "success"
    );
    fs::write(
        &config,
        "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n",
    )
    .unwrap();
    let plugin_dir = home.join("plugins/fixture.local/1.0.0");
    assert!(plugin_dir.is_dir());
    fs::remove_dir_all(plugin_dir).unwrap();
    let state_before = snapshot(&home);
    let after = cli(&home, workspace, &args);
    assert!(
        after.status.success(),
        "{}",
        String::from_utf8_lossy(&after.stderr)
    );
    assert_eq!(after.stdout, before.stdout);
    assert_eq!(snapshot(&home), state_before);
}

#[test]
fn execution_policy_history_partial_ignores_broken_configuration_without_writes() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let root = run(&home, "root", None);
    let child = run(&home, "child", Some(&root));
    fs::write(child.join("state.json"), b"broken").unwrap();
    fs::write(home.join("config.yaml"), b"invalid: [").unwrap();
    let before = snapshot(&home);
    let json = success(
        &home,
        &workspace,
        &["runs", "show", "root", "--execution-policy"],
    );
    let report: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["view"], "historical");
    assert_eq!(report["completeness"], "partial");
    assert!(!report["gaps"].as_array().unwrap().is_empty());
    let text = success(
        &home,
        &workspace,
        &[
            "--format",
            "plain",
            "runs",
            "show",
            "root",
            "--execution-policy",
        ],
    );
    assert!(text.contains("## Execution policy"));
    assert!(text.contains("`root`"));
    assert!(text.contains("`partial`"));
    assert_eq!(snapshot(&home), before);
    assert!(
        !cli(
            &home,
            &workspace,
            &["runs", "show", "missing", "--execution-policy"]
        )
        .status
        .success()
    );
    assert_eq!(snapshot(&home), before);
}

#[test]
fn execution_policy_history_preserves_lease_and_rejects_missing_installation() {
    let repo = support::TestRepo::new();
    run(&repo.home_dir, "root", None);
    support::write_synthetic_lease(&repo, "root", u32::MAX, 60_000);
    let before = snapshot(&repo.home_dir);
    let output = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args(["runs", "show", "root", "--execution-policy"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(snapshot(&repo.home_dir), before);
    fs::remove_file(repo.home_dir.join("installation.json")).unwrap();
    let before = snapshot(&repo.home_dir);
    let output = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args(["runs", "show", "root", "--execution-policy"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!repo.home_dir.join("installation.json").exists());
    assert_eq!(snapshot(&repo.home_dir), before);
}

#[test]
fn execution_policy_history_markdown_contains_child_cleanup_and_escapes_paths() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let root = run(&home, "root", None);
    let child = run(&home, "child", Some(&root));
    for path in [&root, &child] {
        let recipe = path.join("recipe.yaml");
        edit_json(&recipe, |value| {
            value["workspace"] = json!({"path": "/tmp/`<hostile>&", "access": "read_only"});
            value["steps"][1]["execution"] = json!({
                "kind":"invoke", "adapter":"process", "plugin":"fixture",
                "action":"fetch", "execution_kind":"direct"
            });
            let mut cleanup = value["steps"][1].clone();
            cleanup["id"] = json!("cleanup_invoke");
            cleanup["when"] = json!(["success"]);
            value["cleanup"] = json!([cleanup]);
        });
        let bytes = fs::read(recipe).unwrap();
        edit_json(&path.join("state.json"), |state| {
            state["recipe_snapshot"]["sha256"] = json!(sha256(&bytes));
        });
    }
    let before = snapshot(&home);
    let json: Value = serde_json::from_str(&success(
        &home,
        &workspace,
        &["runs", "show", "root", "--execution-policy"],
    ))
    .unwrap();
    let text = success(
        &home,
        &workspace,
        &[
            "--format",
            "text",
            "runs",
            "show",
            "root",
            "--execution-policy",
        ],
    );
    assert_eq!(json["runs"].as_array().unwrap().len(), 2);
    for run in json["runs"].as_array().unwrap() {
        assert!(text.contains(run["run_id"].as_str().unwrap()));
        for step in run["steps"].as_array().unwrap() {
            assert!(text.contains(step["step_path"].as_str().unwrap()));
            assert!(text.contains(step["phase"].as_str().unwrap()));
        }
        assert!(
            run["steps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|step| step["phase"] == "cleanup")
        );
    }
    assert!(text.contains("/tmp/&#96;&lt;hostile&gt;&amp;"));
    assert!(!text.contains("`<hostile>"));
    assert_eq!(snapshot(&home), before);
}

#[test]
fn execution_policy_export_is_masked_and_read_only() {
    let repo = support::TestRepo::new();
    let root = run(&repo.home_dir, "root", None);
    let recipe = root.join("recipe.yaml");
    edit_json(&recipe, |value| {
        value["workspace"] = json!({"path": "/private/`<path>", "access": "read_only"});
        value["steps"][1]["execution"] = json!({
            "kind":"invoke", "adapter":"process", "plugin":"fixture",
            "action":"fetch", "execution_kind":"direct"
        });
    });
    let bytes = fs::read(recipe).unwrap();
    edit_json(&root.join("state.json"), |state| {
        state["recipe_snapshot"]["sha256"] = json!(sha256(&bytes));
    });
    support::write_synthetic_lease(&repo, "root", u32::MAX, 60_000);
    fs::write(repo.home_dir.join("config.yaml"), b"invalid: [").unwrap();
    let before = snapshot(&repo.home_dir);
    let show: Value = serde_json::from_str(&success(
        &repo.home_dir,
        &repo.repo_root,
        &["runs", "show", "root", "--execution-policy"],
    ))
    .unwrap();
    let export: Value = serde_json::from_str(&success(
        &repo.home_dir,
        &repo.repo_root,
        &["--format", "json", "runs", "evidence", "export", "root"],
    ))
    .unwrap();
    let policy = &export["execution_policy"];
    assert_eq!(show["path_mode"], "exact");
    assert_eq!(policy["path_mode"], "masked");
    assert!(show.to_string().contains("/private/"));
    assert!(!policy.to_string().contains("/private/"));
    assert!(policy.to_string().contains("workspace-1"));
    let mut expected = show.clone();
    expected["path_mode"] = json!("masked");
    for run in expected["runs"].as_array_mut().unwrap() {
        for step in run["steps"].as_array_mut().unwrap() {
            step["requested"]["workspace"]["path"] = json!("workspace-1");
        }
    }
    assert_eq!(*policy, expected);
    let typed: transist::execution_policy::ExecutionPolicyReport =
        serde_json::from_value(policy.clone()).unwrap();
    let text = success(
        &repo.home_dir,
        &repo.repo_root,
        &["runs", "evidence", "export", "root"],
    );
    let section = text.split("## Execution policy").nth(1).unwrap();
    assert_eq!(
        format!("## Execution policy{section}").trim_end(),
        typed.render_markdown().trim_end()
    );
    assert!(section.contains("workspace-1"));
    assert!(!section.contains("/private/"));
    assert_eq!(snapshot(&repo.home_dir), before);
    fs::remove_file(repo.home_dir.join("installation.json")).unwrap();
    let before = snapshot(&repo.home_dir);
    assert!(
        !cli(
            &repo.home_dir,
            &repo.repo_root,
            &["runs", "evidence", "export", "root"]
        )
        .status
        .success()
    );
    assert_eq!(snapshot(&repo.home_dir), before);
}

fn assert_parity(home: &Path, workspace: &Path, completeness: &str, descendant: u64) {
    let before = snapshot(home);
    let show = success(home, workspace, &["runs", "show", "root", "--transfers"]);
    let report: Value = serde_json::from_str(&show).unwrap();
    let explicit: Value = serde_json::from_str(&success(
        home,
        workspace,
        &["--format", "json", "runs", "show", "root", "--transfers"],
    ))
    .unwrap();
    let export: Value = serde_json::from_str(&success(
        home,
        workspace,
        &["--format", "json", "runs", "evidence", "export", "root"],
    ))
    .unwrap();
    assert_eq!(report, explicit);
    assert_eq!(report, export["run_tree_transfer_summary"]);
    assert_eq!(report["run_id"], "root");
    assert_eq!(report["completeness"], completeness);
    assert_eq!(report["direct_count"], 0);
    assert_eq!(report["descendant_count"], descendant);
    assert_eq!(report["total_count"], descendant);
    assert_eq!(
        report["dispatches"].as_array().unwrap().len(),
        descendant as usize
    );
    let gaps = report["gaps"].as_array().unwrap();
    if completeness == "complete" {
        assert!(gaps.is_empty());
    } else {
        assert!(
            report["runs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|run| { run["run_id"] == "sibling" && run["recording_mode"] == "disabled" })
        );
        assert!(
            gaps.iter()
                .any(|gap| gap["run_id"] == "sibling" && gap["code"] == "recording_disabled")
        );
        if descendant == 0 {
            assert!(
                gaps.iter()
                    .any(|gap| gap["run_id"] == "child" && gap["code"] == "invalid_record")
            );
            assert!(
                report["runs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|run| { run["run_id"] == "child" && run["recording_mode"] == "unknown" })
            );
        }
    }
    for dispatch in report["dispatches"].as_array().unwrap() {
        let path = Path::new(dispatch["evidence_path"].as_str().unwrap());
        assert!(path.is_relative());
        assert!(
            path.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        );
        assert!(path.starts_with("artifacts"));
    }
    let plain = success(
        home,
        workspace,
        &["--format", "plain", "runs", "show", "root", "--transfers"],
    );
    let markdown = success(home, workspace, &["runs", "evidence", "export", "root"]);
    assert!(plain.contains("## Run-tree external transfers"));
    assert!(plain.contains(&format!(
        "0 direct, {descendant} descendant, {descendant} total"
    )));
    assert!(markdown.contains(plain.trim()));
    assert_eq!(
        export["markdown"].as_str().unwrap().trim_end(),
        markdown.trim_end()
    );
    assert_eq!(snapshot(home), before);
}

#[test]
fn run_tree_transfers_cli_parity_partial_and_fatal_reads() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let root = run(&home, "root", None);
    let child = run(&home, "child", Some(&root));
    let sibling = run(&home, "sibling", Some(&root));
    transfer(&child, 1, SENTINEL);
    transfer(&child, 2, SENTINEL);
    fs::write(workspace.join("sentinel.txt"), SENTINEL).unwrap();
    let workspace_before = snapshot(&workspace);

    assert_parity(&home, &workspace, "complete", 2);
    let raw: Value = serde_json::from_str(&success(
        &home,
        &workspace,
        &["--format", "json", "runs", "show", "root"],
    ))
    .unwrap();
    let saved_state: Value =
        serde_json::from_slice(&fs::read(root.join("state.json")).unwrap()).unwrap();
    assert_eq!(raw, saved_state);

    for path in [sibling.join("state.json"), sibling.join("provenance.json")] {
        edit_json(&path, |value| {
            value["trusted_execution_mode"] = json!(false);
            value["local_only_mode"] = json!(false);
        });
    }
    assert_parity(&home, &workspace, "partial", 2);

    fs::write(child.join("state.json"), b"invalid synthetic state").unwrap();
    assert_parity(&home, &workspace, "partial", 0);
    let markdown = success(&home, &workspace, &["runs", "evidence", "export", "root"]);
    assert!(markdown.contains("Gate evidence unavailable"));

    let before = snapshot(&home);
    for flag in ["--failed", "--success", "--all", "--tui"] {
        assert!(
            !cli(
                &home,
                &workspace,
                &["runs", "show", "root", "--transfers", flag]
            )
            .status
            .success()
        );
    }
    assert!(
        !cli(
            &home,
            &workspace,
            &["--format", "yaml", "runs", "show", "root", "--transfers"]
        )
        .status
        .success()
    );
    assert!(
        !cli(
            &home,
            &workspace,
            &["runs", "show", "missing", "--transfers"]
        )
        .status
        .success()
    );
    assert!(
        !cli(
            &home,
            &workspace,
            &["runs", "evidence", "export", "missing"]
        )
        .status
        .success()
    );
    assert_eq!(snapshot(&home), before);

    fs::write(root.join("state.json"), b"invalid root state").unwrap();
    let before = snapshot(&home);
    assert!(
        !cli(&home, &workspace, &["runs", "show", "root", "--transfers"])
            .status
            .success()
    );
    assert!(
        !cli(&home, &workspace, &["runs", "evidence", "export", "root"])
            .status
            .success()
    );
    assert_eq!(snapshot(&home), before);
    assert_eq!(snapshot(&workspace), workspace_before);
}

#[test]
fn run_tree_transfers_independent_contract_parity_is_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let root = run(&home, "root", None);
    for path in [root.join("state.json"), root.join("provenance.json")] {
        edit_json(&path, |value| {
            value["trusted_execution_mode"] = json!(false);
            value["local_only_mode"] = json!(false);
            value["transfer_recording"] = json!("always");
        });
    }
    let recipe_path = root.join("recipe.yaml");
    edit_json(&recipe_path, |recipe| {
        recipe["steps"][1]["execution"] = json!({
            "kind":"invoke", "adapter":"process", "plugin":"p",
            "action":"a", "execution_kind":"process"
        });
    });
    let bytes = fs::read(&recipe_path).unwrap();
    edit_json(&root.join("state.json"), |state| {
        state["recipe_snapshot"]["sha256"] = json!(sha256(&bytes));
    });
    write_json(
        &root.join("step_executions/step/execution_001.json"),
        &json!({
            "run_id":"root", "step_id":"step", "execution":1, "status":"interrupted"
        }),
    );
    let before = snapshot(&home);
    let show: Value = serde_json::from_str(&success(
        &home,
        &workspace,
        &["runs", "show", "root", "--transfers"],
    ))
    .unwrap();
    let export: Value = serde_json::from_str(&success(
        &home,
        &workspace,
        &["--format", "json", "runs", "evidence", "export", "root"],
    ))
    .unwrap();
    assert_eq!(show, export["run_tree_transfer_summary"]);
    assert_eq!(show["runs"][0]["recording_mode"], "enabled");
    assert_eq!(show["completeness"], "partial");
    assert!(
        show["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["code"] == "interrupted_execution")
    );
    let plain = success(
        &home,
        &workspace,
        &["--format", "plain", "runs", "show", "root", "--transfers"],
    );
    let markdown = success(&home, &workspace, &["runs", "evidence", "export", "root"]);
    assert!(plain.contains("interrupted_execution"));
    assert!(markdown.contains(plain.trim()));
    assert_eq!(snapshot(&home), before);
}

#[test]
fn real_runtime_transfer_tree_retry_local_child_and_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path();
    runtime_test_support::init_repo(workspace);
    runtime_test_support::install_fixture_local_process_plugin(workspace);
    let plugin = workspace.join("external-plugin");
    runtime_test_support::write_fixture_process_plugin_dir(&plugin);
    let script_path = plugin.join("plugin.py");
    let script = fs::read_to_string(&script_path).unwrap();
    let marker = workspace.join("first-attempt");
    let replacement = format!(
        r#"if action == "emit" and payload.get("fail_once"):
    from pathlib import Path
    marker = Path({:?})
    if not marker.exists():
        marker.write_text("failed")
        result = success_result(request, payload)
        result["status"] = "failed"
        result["error"] = {{"code":"transport_error","class":"transport","message":"retry","retryability":"safe"}}
        emit(result)
        raise SystemExit(0)

if action == "emit":"#,
        marker.to_str().unwrap()
    );
    fs::write(
        &script_path,
        script.replacen("if action == \"emit\":", &replacement, 1),
    )
    .unwrap();
    let ctx = transist::TransistContext::repo_local(workspace);
    ctx.install_plugin_file(&plugin.join("plugin.yaml"))
        .unwrap();
    runtime_test_support::write_flow(
        workspace,
        "child.yaml",
        r#"schema: transist.module.v1
id: child
version: v1
plugins: {fixture.process: 1.0.0}
steps:
  - id: child_external
    uses: process:fixture.process/emit
    with: {}
"#,
    );
    let flow = runtime_test_support::write_flow(
        workspace,
        "root.yaml",
        r#"schema: transist.flow.v1
id: transfer_tree
version: v1
plugins: {fixture.process: 1.0.0, fixture.local: 1.0.0}
modules: {child: {path: child.yaml}}
steps:
  - id: external
    uses: process:fixture.process/emit
    with: {fail_once: true, retry_max: 1, retry_wait_ms: 0}
  - id: local
    uses: process:fixture.local/emit
    with: {}
  - id: child
    module: child
cleanup:
  - id: release
    when: [success]
    uses: process:fixture.process/emit
    with: {}
"#,
    );
    runtime_test_support::compile_prepare(
        workspace,
        &flow,
        "transfer_tree@v1",
        "root",
        BTreeMap::new(),
    );
    let result = ctx.run_started_run("root").unwrap();
    assert_eq!(
        result.status,
        "success",
        "{}",
        runtime_test_support::read_state(workspace, "root")
    );
    assert_eq!(
        runtime_test_support::read_execution(workspace, "root", "external", 1)["status"],
        "failed"
    );
    assert_eq!(
        runtime_test_support::read_execution(workspace, "root", "external", 2)["status"],
        "success"
    );
    let home = transist::repo_local_home_dir(workspace);
    let before = snapshot(&home);
    let show: Value = serde_json::from_str(&success(
        &home,
        workspace,
        &["runs", "show", "root", "--transfers"],
    ))
    .unwrap();
    let export: Value = serde_json::from_str(&success(
        &home,
        workspace,
        &["--format", "json", "runs", "evidence", "export", "root"],
    ))
    .unwrap();
    assert_eq!(show, export["run_tree_transfer_summary"]);
    assert_eq!(show["direct_count"], 3);
    assert_eq!(show["descendant_count"], 1);
    assert_eq!(show["total_count"], 4);
    assert_eq!(show["completeness"], "complete");
    assert!(show["gaps"].as_array().unwrap().is_empty());
    let dispatches = show["dispatches"].as_array().unwrap();
    assert_eq!(
        dispatches
            .iter()
            .filter(|item| item["run_id"] == "root" && item["step_id"] == "external")
            .count(),
        2
    );
    assert!(
        dispatches
            .iter()
            .any(|item| item["run_id"] == "root" && item["step_id"] == "release")
    );
    assert!(
        dispatches
            .iter()
            .any(|item| item["run_id"] != "root" && item["step_id"] == "child_external")
    );
    assert!(dispatches.iter().all(|item| item["step_id"] != "local"));
    assert!(
        show["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["recording_mode"] == "enabled")
    );
    let repeated: Value = serde_json::from_str(&success(
        &home,
        workspace,
        &["runs", "show", "root", "--transfers"],
    ))
    .unwrap();
    assert_eq!(show, repeated);
    let repeated_export: Value = serde_json::from_str(&success(
        &home,
        workspace,
        &["--format", "json", "runs", "evidence", "export", "root"],
    ))
    .unwrap();
    assert_eq!(export, repeated_export);
    assert_eq!(snapshot(&home), before);
}
