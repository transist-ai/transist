// SPDX-License-Identifier: MPL-2.0
//! Synthetic storage fixtures for run-tree transfer inspection.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use transist_core::{KernelRunSnapshot, PersistedRunRecord};

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    edit(&mut value);
    write_json(path, &value);
}

// Each run has a published locator, a digest-pinned synthetic recipe and v1
// provenance. Children are physically nested and carry explicit lineage.
pub(in crate::application::runs) fn run(
    home: &Path,
    id: &str,
    parent: Option<(&str, &Path)>,
) -> PathBuf {
    let relative = match parent {
        Some((_, root)) => root
            .strip_prefix(home.join("runs"))
            .unwrap()
            .join("contained_runs")
            .join(format!("run_{id}")),
        None => PathBuf::from(format!("run_{id}")),
    };
    let root_id = parent.map_or(id, |_| "root");
    let root = home.join("runs").join(&relative);
    write_json(
        &home.join(format!("runs/_index/run_{id}.json")),
        &json!({
            "schema": "transist.run_locator.v1", "run_id": id,
            "root_run_id": root_id, "parent_run_id": parent.map(|p| p.0),
            "relative_path": relative
        }),
    );
    let child_recipe =
        json!({"schema":"transist.recipe.v1", "workflow":{"id":"wf","version":"v1"}});
    let recipe = json!({
        "schema":"transist.recipe.v1", "workflow":{"id":"wf","version":"v1"},
        "steps":[
            {"id":"child","execution":{"kind":"subflow","recipe":child_recipe}},
            {"id":"step","execution":{"kind":"control","primitive":"noop"}}
        ]
    });
    let recipe_bytes = serde_json::to_vec(&recipe).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("recipe.yaml"), &recipe_bytes).unwrap();
    let state = PersistedRunRecord::from_snapshot(
        KernelRunSnapshot::new(id, "wf", "v1", &["child".into(), "step".into()]),
        None,
        None,
        BTreeMap::new(),
        0,
        1,
        1,
    );
    let mut state = json!(state);
    state["status"] = json!("success");
    state["trusted_execution_mode"] = json!(true);
    state["recipe_snapshot"] = json!({
        "path":"recipe.yaml", "sha256":hex::encode(Sha256::digest(&recipe_bytes))
    });
    if let Some((parent_id, _)) = parent {
        state["lineage"] = json!({
            "mode":"fresh", "root_run_id":root_id,
            "parent_run_id":parent_id, "parent_step_id":"child"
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

fn transfer(root: &Path, id: &str, n: u32) {
    let relative =
        format!("artifacts/step/execution_{n:03}/evidence/transist_external_transfer_{n}.json");
    write_json(
        &root.join(&relative),
        &json!({
            "schema":"transist.external_transfer.v1", "run_id":id, "step_id":"step",
            "execution":n, "timestamp_ms":1, "adapter_kind":"process",
            "provider":"provider", "provider_kind":"external", "redaction_applied":false,
            "policy_decision":{"allowed":true,"mode":"trusted_execution"}
        }),
    );
    write_json(
        &root.join(format!("step_executions/step/execution_{n:03}.json")),
        &json!({
            "run_id":id, "step_id":"step", "execution":n, "status":"success"
        }),
    );
    edit_json(&root.join("state.json"), |state| {
        state["executions"]["step"] = json!(n);
        state["steps"]["step"]["executions"] = json!(n);
    });
    edit_json(&root.join("provenance.json"), |provenance| {
        let ledger = &mut provenance["external_transfer_summary"];
        ledger["external_transfers"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "step_id":"step", "evidence_path":relative, "adapter_kind":"process",
                "provider":"provider", "provider_kind":"external", "timestamp_ms":1
            }));
        ledger["count"] = json!(ledger["external_transfers"].as_array().unwrap().len());
    });
}

#[test]
fn transfer_tree_missing_immutable_execution_keeps_transfer_but_is_partial() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    transfer(&root, "root", 1);
    fs::remove_file(root.join("step_executions/step/execution_001.json")).unwrap();
    // A transfer can precede the projected execution count.
    edit_json(&root.join("state.json"), |state| {
        state["executions"]["step"] = json!(0);
        state["steps"]["step"]["executions"] = json!(0);
    });
    let summary = report(home.path(), "root");
    assert_eq!(summary["total_count"], 1);
    assert_eq!(summary["completeness"], "partial");
    assert!(summary["gaps"].as_array().unwrap().iter().any(|gap| {
        gap["run_id"] == "root"
            && gap["step_id"] == "step"
            && gap["execution"] == 1
            && gap["source"] == "execution"
            && gap["code"] == "missing_record"
    }));
}

fn child_execution(root: &Path, id: &str, n: u32, child: &str) {
    let result = json!({
        "type":"tep.invoke.result.v1", "protocol_version":"1", "invoke_id":"invoke",
        "run_id":id, "step_id":"child", "execution":n, "status":"success",
        "timing":{"duration_ms":1,"started_at":"2026-01-01T00:00:00Z","finished_at":"2026-01-01T00:00:01Z"},
        "output":{"child_run_id":child}
    });
    write_json(
        &root.join(format!("step_executions/child/execution_{n:03}.json")),
        &json!({
            "run_id":id, "step_id":"child", "execution":n, "status":"success",
            "result":result
        }),
    );
    edit_json(&root.join("state.json"), |state| {
        state["executions"]["child"] = json!(n);
        state["steps"]["child"]["executions"] = json!(n);
        state["steps"]["child"]["last_result"] = result;
    });
}

fn report(home: &Path, id: &str) -> Value {
    serde_json::to_value(super::run_tree_transfer_summary(home, id).unwrap()).unwrap()
}

fn has_gap(report: &Value, id: &str, code: &str) -> bool {
    report["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|gap| gap["run_id"] == id && gap["code"] == code)
}

#[test]
fn transfer_tree_counts_descendants_and_selects_subtrees() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let child = run(home.path(), "child", Some(("root", &root)));
    let grandchild = run(home.path(), "grandchild", Some(("child", &child)));
    transfer(&child, "child", 1);
    transfer(&child, "child", 2);
    let summary = report(home.path(), "root");
    assert_eq!(
        (
            summary["direct_count"].as_u64(),
            summary["descendant_count"].as_u64(),
            summary["total_count"].as_u64()
        ),
        (Some(0), Some(2), Some(2))
    );
    assert_eq!(summary["completeness"], "complete");
    assert_eq!(summary["runs"].as_array().unwrap().len(), 3);
    assert_eq!(summary, report(home.path(), "root"));
    let subtree = report(home.path(), "child");
    assert_eq!(subtree["direct_count"], 2);
    assert_eq!(subtree["descendant_count"], 0);
    assert_eq!(subtree["runs"][0]["parent_run_id"], Value::Null);
    assert_eq!(subtree["runs"].as_array().unwrap().len(), 2);
    assert!(grandchild.exists());
}

#[test]
fn transfer_tree_recording_modes_use_saved_flags_not_home_settings() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let state = root.join("state.json");
    let provenance = root.join("provenance.json");
    for (trusted, local, mode, gap) in [
        (Some(true), Some(false), "enabled", None),
        (
            Some(false),
            Some(false),
            "disabled",
            Some("recording_disabled"),
        ),
        (None, Some(false), "unknown", Some("recording_unknown")),
        (Some(false), Some(true), "enabled", None),
    ] {
        for path in [&state, &provenance] {
            edit_json(path, |value| {
                for (key, flag) in [
                    ("trusted_execution_mode", trusted),
                    ("local_only_mode", local),
                ] {
                    if let Some(flag) = flag {
                        value[key] = json!(flag);
                    } else {
                        value.as_object_mut().unwrap().remove(key);
                    }
                }
            });
        }
        let summary = report(home.path(), "root");
        assert_eq!(summary["runs"][0]["recording_mode"], mode);
        assert_eq!(summary["total_count"], 0);
        if let Some(gap) = gap {
            assert!(has_gap(&summary, "root", gap));
            assert_eq!(summary["completeness"], "partial");
        } else {
            assert_eq!(summary["completeness"], "complete");
        }
        fs::write(
            home.path().join("settings.yaml"),
            "trusted_execution_mode: false\n",
        )
        .unwrap();
        assert_eq!(summary, report(home.path(), "root"));
    }
    edit_json(&provenance, |value| value["local_only_mode"] = json!(false));
    let summary = report(home.path(), "root");
    assert_eq!(summary["runs"][0]["recording_mode"], "unknown");
    assert!(has_gap(&summary, "root", "mode_conflict"));
}

#[test]
fn transfer_tree_independent_recording_contract_and_conflicts() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let state = root.join("state.json");
    let provenance = root.join("provenance.json");
    for path in [&state, &provenance] {
        edit_json(path, |value| {
            value["trusted_execution_mode"] = json!(false);
            value["local_only_mode"] = json!(false);
            value["transfer_recording"] = json!("always");
        });
    }
    let summary = report(home.path(), "root");
    assert_eq!(summary["runs"][0]["recording_mode"], "enabled");
    assert_eq!(summary["completeness"], "complete");

    for path in [&state, &provenance] {
        edit_json(path, |value| {
            value.as_object_mut().unwrap().remove("transfer_recording");
        });
        let summary = report(home.path(), "root");
        assert_eq!(summary["runs"][0]["recording_mode"], "unknown");
        assert!(has_gap(&summary, "root", "mode_conflict"));
        edit_json(path, |value| value["transfer_recording"] = json!("always"));
    }
    for flag in ["trusted_execution_mode", "local_only_mode"] {
        edit_json(&provenance, |value| value[flag] = json!(true));
        let summary = report(home.path(), "root");
        assert_eq!(summary["runs"][0]["recording_mode"], "unknown");
        assert!(has_gap(&summary, "root", "mode_conflict"));
        edit_json(&provenance, |value| value[flag] = json!(false));
    }
    for invalid in [json!(null), json!("future"), json!(true)] {
        edit_json(&provenance, |value| value["transfer_recording"] = invalid);
        let summary = report(home.path(), "root");
        assert_eq!(summary["runs"][0]["recording_mode"], "enabled");
        assert!(has_gap(&summary, "root", "invalid_record"));
    }
    fs::remove_file(&provenance).unwrap();
    let summary = report(home.path(), "root");
    assert_eq!(summary["runs"][0]["recording_mode"], "enabled");
    assert!(has_gap(&summary, "root", "missing_record"));
    assert_eq!(summary["completeness"], "partial");
    edit_json(&state, |value| {
        value["transfer_recording"] = json!("future")
    });
    assert!(super::run_tree_transfer_summary(home.path(), "root").is_err());
}

#[test]
fn transfer_tree_interrupted_invokes_are_partial_only_for_new_contract() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let child = run(home.path(), "child", Some(("root", &root)));
    for dir in [&root, &child] {
        for path in [dir.join("state.json"), dir.join("provenance.json")] {
            edit_json(&path, |value| value["transfer_recording"] = json!("always"));
        }
        let recipe_path = dir.join("recipe.yaml");
        edit_json(&recipe_path, |recipe| {
            recipe["steps"][1]["execution"] = json!({
                "kind":"invoke", "adapter":"process", "plugin":"p",
                "action":"a", "execution_kind":"process"
            });
        });
        let bytes = fs::read(&recipe_path).unwrap();
        edit_json(&dir.join("state.json"), |state| {
            state["recipe_snapshot"]["sha256"] = json!(hex::encode(Sha256::digest(&bytes)));
        });
    }
    transfer(&child, "child", 1);
    edit_json(
        &child.join("step_executions/step/execution_001.json"),
        |record| {
            record["status"] = json!("interrupted");
        },
    );
    write_json(
        &root.join("step_executions/step/execution_001.json"),
        &json!({
            "run_id":"root", "step_id":"step", "execution":1, "status":"interrupted"
        }),
    );
    write_json(
        &root.join("step_executions/child/execution_001.json"),
        &json!({
            "run_id":"root", "step_id":"child", "execution":1, "status":"interrupted"
        }),
    );
    let summary = report(home.path(), "root");
    assert_eq!(summary["completeness"], "partial");
    assert_eq!(summary["total_count"], 1);
    for id in ["root", "child"] {
        assert!(summary["gaps"].as_array().unwrap().iter().any(|gap| {
            gap["run_id"] == id
                && gap["step_id"] == "step"
                && gap["execution"] == 1
                && gap["source"] == "execution"
                && gap["code"] == "interrupted_execution"
        }));
    }
    assert!(
        !summary["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| { gap["step_id"] == "child" && gap["code"] == "interrupted_execution" })
    );
    edit_json(
        &root.join("step_executions/step/execution_001.json"),
        |record| record["status"] = json!("success"),
    );
    assert!(!has_gap(
        &report(home.path(), "root"),
        "root",
        "interrupted_execution"
    ));
    for dir in [&root, &child] {
        for path in [dir.join("state.json"), dir.join("provenance.json")] {
            edit_json(&path, |value| {
                value.as_object_mut().unwrap().remove("transfer_recording");
            });
        }
    }
    let legacy = report(home.path(), "root");
    assert!(!has_gap(&legacy, "root", "interrupted_execution"));
    assert!(!has_gap(&legacy, "child", "interrupted_execution"));
}

#[test]
fn transfer_tree_interrupted_invokes_exclude_known_local_attempts() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    for path in [root.join("state.json"), root.join("provenance.json")] {
        edit_json(&path, |value| value["transfer_recording"] = json!("always"));
    }
    let recipe_path = root.join("recipe.yaml");
    edit_json(&recipe_path, |recipe| {
        recipe["steps"][1]["execution"] = json!({
            "kind":"invoke", "adapter":"process", "plugin":"p",
            "action":"a", "execution_kind":"process"
        });
    });
    edit_json(&root.join("state.json"), |state| {
        state["recipe_snapshot"]["sha256"] =
            json!(hex::encode(Sha256::digest(fs::read(&recipe_path).unwrap())));
        state["steps"]["step"]["executions"] = json!(1);
        state["executions"]["step"] = json!(1);
    });
    let matched_request = json!({
        "type":"tep.invoke.request.v1", "protocol_version":"1", "invoke_id":"invoke",
        "run_id":"root", "workflow_id":"wf", "step":{"id":"step","execution":1},
        "adapter_kind":"process", "action":"a",
        "paths":{"run_root":"","artifacts_dir":"","evidence_dir":"","workspace_dir":""},
        "metadata":{"provider_kind":"local","plugin_id":"p"}
    });
    let mut stale_request = matched_request.clone();
    stale_request["step"]["execution"] = json!(2);
    let mut unknown_provider = matched_request.clone();
    unknown_provider["metadata"] = json!({});
    let mut external_request = matched_request.clone();
    external_request["metadata"]["provider_kind"] = json!("external");
    let execution_path = root.join("step_executions/step/execution_001.json");
    for (request, gap) in [
        (matched_request, false),
        (stale_request, true),
        (unknown_provider, true),
        (external_request, true),
        (Value::Null, true),
    ] {
        write_json(
            &execution_path,
            &json!({
                "run_id":"root", "step_id":"step", "execution":1, "status":"interrupted",
                "request":request
            }),
        );
        let summary = report(home.path(), "root");
        assert_eq!(has_gap(&summary, "root", "interrupted_execution"), gap);
        assert_eq!(
            summary["completeness"],
            if gap { "partial" } else { "complete" }
        );
        assert_eq!(summary["total_count"], 0);
    }
    for path in [root.join("state.json"), root.join("provenance.json")] {
        edit_json(&path, |value| value["local_only_mode"] = json!(true));
    }
    let summary = report(home.path(), "root");
    assert_eq!(summary["completeness"], "complete");
    assert!(!has_gap(&summary, "root", "interrupted_execution"));

    edit_json(&root.join("provenance.json"), |value| {
        value["local_only_mode"] = json!(false);
    });
    let summary = report(home.path(), "root");
    assert!(has_gap(&summary, "root", "mode_conflict"));
    assert!(has_gap(&summary, "root", "interrupted_execution"));
}

#[test]
fn transfer_tree_bad_child_does_not_hide_healthy_sibling() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let bad = run(home.path(), "bad", Some(("root", &root)));
    let good = run(home.path(), "good", Some(("root", &root)));
    transfer(&good, "good", 1);
    fs::write(bad.join("state.json"), b"broken").unwrap();
    let summary = report(home.path(), "root");
    assert_eq!(summary["total_count"], 1);
    assert_eq!(summary["completeness"], "partial");
    assert!(has_gap(&summary, "bad", "invalid_record"));
    assert!(
        summary["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["run_id"] == "bad" && row["recording_mode"] == "unknown")
    );
}

#[test]
fn transfer_tree_unreadable_provisional_child_does_not_claim_a_later_edge() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let parent = run(home.path(), "parent", Some(("root", &root)));
    child_execution(&root, "root", 1, "missing");
    child_execution(&parent, "parent", 1, "missing");

    let summary = report(home.path(), "root");
    assert_eq!(summary["completeness"], "partial");
    assert!(has_gap(&summary, "missing", "missing_record"));
    assert!(!has_gap(&summary, "parent", "link_conflict"));
    assert_eq!(
        summary["runs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["run_id"] == "missing")
            .count(),
        1
    );
}

#[test]
fn transfer_tree_rejects_forged_lineage_and_ignores_replay_source() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let forged = run(home.path(), "forged", Some(("root", &root)));
    edit_json(&forged.join("state.json"), |state| {
        state["lineage"]["parent_step_id"] = json!("step")
    });
    let unrelated = run(home.path(), "unrelated", None);
    transfer(&unrelated, "unrelated", 1);
    edit_json(&root.join("state.json"), |state| {
        state["lineage"] =
            json!({"mode":"replay","root_run_id":"root","source_run_id":"unrelated"});
    });
    let summary = report(home.path(), "root");
    assert_eq!(summary["total_count"], 0);
    assert!(has_gap(&summary, "root", "link_conflict"));
    assert!(
        !summary["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["run_id"] == "unrelated" || row["run_id"] == "forged")
    );
}

#[test]
fn transfer_tree_reused_and_fresh_children_count_once_and_cycles_are_rejected() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let first = run(home.path(), "first", Some(("root", &root)));
    let second = run(home.path(), "second", Some(("root", &root)));
    transfer(&first, "first", 1);
    transfer(&second, "second", 1);
    child_execution(&root, "root", 1, "first");
    child_execution(&root, "root", 2, "first");
    child_execution(&root, "root", 3, "second");
    child_execution(&first, "first", 1, "root");
    let summary = report(home.path(), "root");
    assert_eq!(summary["total_count"], 2);
    assert_eq!(summary["runs"].as_array().unwrap().len(), 3);
    assert!(has_gap(&summary, "first", "link_conflict"));
}

#[test]
fn transfer_tree_invalid_root_is_fatal_and_incomplete_records_are_gaps() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    edit_json(&root.join("state.json"), |state| {
        state["status"] = json!("running")
    });
    edit_json(&root.join("provenance.json"), |value| {
        value.as_object_mut().unwrap().remove("finalized_at_ms");
    });
    assert!(has_gap(
        &report(home.path(), "root"),
        "root",
        "not_finalized"
    ));
    fs::remove_file(root.join("provenance.json")).unwrap();
    assert!(has_gap(
        &report(home.path(), "root"),
        "root",
        "missing_record"
    ));
    fs::write(root.join(".recipe-sync.intent.json"), b"pending").unwrap();
    assert!(super::run_tree_transfer_summary(home.path(), "root").is_err());
    fs::remove_file(root.join(".recipe-sync.intent.json")).unwrap();
    fs::write(root.join("state.json"), b"bad").unwrap();
    assert!(super::run_tree_transfer_summary(home.path(), "root").is_err());
}

pub(in crate::application::runs) fn history(home: &Path, id: &str) -> Value {
    json!(super::execution_policy::run_execution_policy(home, id).unwrap())
}

fn history_invoke(root: &Path, network: Value) {
    let path = root.join("recipe.yaml");
    edit_json(&path, |recipe| {
        recipe["workspace"] = json!({"path": "/saved-workspace", "access": "read_only"});
        recipe["steps"][1] = json!({
            "id": "step",
            "execution": {
                "kind": "invoke", "adapter": "http", "plugin": "fixture",
                "plugin_version": "v1", "action": "fetch", "execution_kind": "direct"
            }
        });
        if !network.is_null() {
            recipe["steps"][1]["network_policy"] = network.clone();
            recipe["steps"][1]["effective_network_policy"] = network;
            recipe["steps"][1]["effective_network_policy_source"] = json!("step");
            recipe["steps"][1]["filesystem_policy"] = json!({"workspace_access": {"mode": "full"}});
            recipe["steps"][1]["effective_filesystem_policy"] =
                json!({"workspace_access": {"mode": "read_only"}});
            recipe["steps"][1]["effective_filesystem_policy_source"] = json!("step");
        }
    });
    edit_json(&root.join("state.json"), |state| {
        state["recipe_snapshot"]["sha256"] =
            json!(hex::encode(Sha256::digest(fs::read(path).unwrap())));
    });
}

fn history_request(id: &str, execution: u32) -> Value {
    let workspace = json!({
        "capability": "filesystem", "resource": "workspace:///saved-workspace", "operations": ["read"]
    });
    let origin = json!({
        "capability": "network", "resource": "https://api.example.com", "operations": ["connect"]
    });
    let unevaluated = json!({
        "capability": "network", "resource": "https://other.example.com", "operations": ["redirect"]
    });
    json!({
        "type": "tep.invoke.request.v1", "protocol_version": "1",
        "invoke_id": format!("invoke-{execution}"), "run_id": id, "workflow_id": "wf",
        "step": {"id": "step", "execution": execution},
        "adapter_kind": "http", "action": "fetch",
        "input": {"value": "SECRET-FROM-INPUT"},
        "paths": {
            "run_root": "/private-run", "workspace_dir": "/private-staging",
            "artifacts_dir": "/private-artifacts", "evidence_dir": "/private-evidence"
        },
        "metadata": {"provider_kind": "local", "secret_refs": ["SECRET-REF"]},
        "requested_capabilities": [origin, workspace, unevaluated],
        "policy": {
            "network": {"mode": "loopback", "source": "builtin"},
            "filesystem": {
                "workspace_root": "/saved-workspace", "workspace_access": {"mode": "read_only"},
                "source": "step"
            },
            "requested_capabilities": [workspace, origin],
            "granted_capabilities": [workspace],
            "denial_reason": "capability_not_granted",
            "runtime_auth_context": {"secret": "SECRET-FROM-AUTH"}
        }
    })
}

fn history_record(root: &Path, id: &str, execution: u32, status: &str, request: Value) {
    write_json(
        &root.join(format!(
            "step_executions/step/execution_{execution:03}.json"
        )),
        &json!({
            "run_id": id, "step_id": "step", "execution": execution, "status": status,
            "request": request
        }),
    );
}

#[test]
fn execution_policy_history_builtin_filesystem_default_requires_saved_evidence() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    history_invoke(&root, Value::Null);
    let recipe = root.join("recipe.yaml");
    edit_json(&recipe, |value| {
        value["steps"][1]["filesystem_policy"] = json!({"read_allow_paths": ["/external"]});
        value["steps"][1]["effective_filesystem_policy"] =
            json!({"read_allow_paths": ["/external"]});
        value["steps"][1]["effective_filesystem_policy_source"] = json!("builtin");
    });
    edit_json(&root.join("state.json"), |state| {
        state["recipe_snapshot"]["sha256"] =
            json!(hex::encode(Sha256::digest(fs::read(&recipe).unwrap())));
    });
    let mut request = history_request("root", 1);
    request["policy"]["filesystem"] = json!({
        "source": "builtin", "workspace_access": null, "read_allow_paths": ["/external"]
    });
    history_record(&root, "root", 1, "success", request.clone());
    request["policy"]["filesystem"]
        .as_object_mut()
        .unwrap()
        .remove("workspace_access");
    history_record(&root, "root", 2, "success", request.clone());
    request["policy"]["filesystem"]["workspace_access"] = Value::Null;
    request["policy"]["filesystem"]
        .as_object_mut()
        .unwrap()
        .remove("source");
    history_record(&root, "root", 3, "success", request);

    let report = history(home.path(), "root");
    let step = &report["runs"][0]["steps"][0];
    assert!(step["requested"]["step"]["filesystem"]["workspace_access"].is_null());
    assert_eq!(step["resolved"]["filesystem"]["workspace_access"], "full");
    assert_eq!(
        step["attempts"][0]["effective"]["filesystem"]["workspace_access"],
        "full"
    );
    assert!(step["attempts"][1]["effective"]["filesystem"]["workspace_access"].is_null());
    assert!(step["attempts"][2]["effective"]["filesystem"]["workspace_access"].is_null());
}

#[test]
fn execution_policy_history_prepared_failed_and_retried_use_only_saved_attempts() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    history_invoke(
        &root,
        json!({"mode": "allowlist", "allow_hosts": ["api.example.com"]}),
    );
    edit_json(&root.join("state.json"), |state| {
        state["status"] = json!("planned");
        state["steps"]["step"]["last_request"] = history_request("root", 99);
        state["preflight"] = Value::Null;
        state["local_only_mode"] = json!(true);
    });
    edit_json(&root.join("provenance.json"), |record| {
        record["finalized_at_ms"] = Value::Null;
        record["local_only_mode"] = json!(true);
    });
    let prepared = history(home.path(), "root");
    assert_eq!(prepared["completeness"], "partial");
    assert_eq!(prepared["runs"][0]["steps"][0]["attempts"], json!([]));
    assert!(has_gap(&prepared, "root", "not_finalized"));

    history_record(&root, "root", 1, "failed", history_request("root", 1));
    edit_json(&root.join("state.json"), |state| {
        state["status"] = json!("failed");
    });
    edit_json(&root.join("provenance.json"), |record| {
        record["finalized_at_ms"] = json!(2);
    });
    let failed = history(home.path(), "root");
    assert_eq!(failed["completeness"], "complete");
    assert_eq!(
        failed["runs"][0]["steps"][0]["attempts"][0]["status"],
        "failed"
    );

    let mut retry = history_request("root", 2);
    retry["policy"]
        .as_object_mut()
        .unwrap()
        .remove("denial_reason");
    retry["policy"]
        .as_object_mut()
        .unwrap()
        .remove("granted_capabilities");
    history_record(&root, "root", 2, "success", retry);
    history_record(&root, "root", 3, "interrupted", Value::Null);
    let report = history(home.path(), "root");
    let step = &report["runs"][0]["steps"][0];
    assert_eq!(step["resolved"]["network"]["mode"], "allowlist");
    assert_eq!(step["resolved"]["network"]["source"], "step");
    assert_eq!(step["requested"]["workspace"]["path"], "/saved-workspace");
    let attempts = step["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0]["execution"], 1);
    assert_eq!(attempts[0]["status"], "failed");
    assert_eq!(attempts[0]["provider_kind"], "local");
    assert_eq!(attempts[0]["effective"]["network"]["mode"], "loopback");
    assert_eq!(attempts[0]["effective"]["network"]["source"], "builtin");
    assert_eq!(
        attempts[0]["effective"]["filesystem"]["workspace_root"],
        "/saved-workspace"
    );
    assert_eq!(
        attempts[0]["changes"],
        json!(["local_only_ceiling", "workspace_read_only_ceiling"])
    );
    assert_eq!(attempts[0]["denial_reason"], "capability_not_granted");
    assert_eq!(attempts[0]["grants"][0]["coverage"], "granted");
    assert_eq!(attempts[0]["grants"][1]["coverage"], "missing");
    assert_eq!(attempts[0]["grants"][2]["coverage"], "unknown");
    assert_eq!(attempts[1]["status"], "success");
    assert_eq!(attempts[1]["grants"][1]["coverage"], "unknown");
    assert!(attempts[1]["denial_reason"].is_null());
    assert!(attempts.iter().all(|attempt| attempt["support"].is_null()));
    assert_eq!(attempts[2]["execution"], 3);
    assert_eq!(attempts[2]["status"], "interrupted");
    assert!(has_gap(&report, "root", "interrupted_execution"));
    assert!(has_gap(&report, "root", "missing_record"));
    assert!(!report.to_string().contains("SECRET-"));
    assert!(!report.to_string().contains("/private-"));

    fs::write(home.path().join("config.yaml"), "not: [valid").unwrap();
    assert_eq!(report, history(home.path(), "root"));
}

#[test]
fn execution_policy_history_rejects_misattributed_requests_and_corrupt_records() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    history_invoke(&root, Value::Null);
    for (index, key) in [
        "run_id",
        "workflow_id",
        "step_id",
        "ordinal",
        "adapter_kind",
        "action",
    ]
    .into_iter()
    .enumerate()
    {
        let ordinal = (index + 1) as u32;
        let mut request = history_request("root", ordinal);
        match key {
            "step_id" => request["step"]["id"] = json!("different"),
            "ordinal" => request["step"]["execution"] = json!(99),
            "adapter_kind" => request["adapter_kind"] = json!("process"),
            other => request[other] = json!("different"),
        }
        history_record(&root, "root", ordinal, "failed", request);
    }
    fs::write(
        root.join("step_executions/step/execution_007.json"),
        "invalid",
    )
    .unwrap();
    let report = history(home.path(), "root");
    assert_eq!(report["completeness"], "partial");
    let attempts = report["runs"][0]["steps"][0]["attempts"]
        .as_array()
        .unwrap();
    assert_eq!(attempts.len(), 6);
    for (index, attempt) in attempts.iter().enumerate() {
        assert_eq!(attempt["execution"], index + 1);
        assert_eq!(attempt["status"], "failed");
        assert!(attempt["provider_kind"].is_null());
        assert!(attempt["effective"]["network"].is_null());
        assert_eq!(attempt["grants"], json!([]));
        assert!(attempt["denial_reason"].is_null());
    }
    let gaps = report["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 7);
    assert!(
        gaps[..6]
            .iter()
            .all(|gap| gap["source"] == "request" && gap["code"] == "invalid_record")
    );
    assert_eq!(gaps[6]["execution"], 7);
    assert_eq!(gaps[6]["source"], "execution");

    fs::write(root.join("recipe.yaml"), "{}").unwrap();
    let report = history(home.path(), "root");
    assert_eq!(report["runs"][0]["steps"], json!([]));
    assert!(
        report["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["source"] == "recipe")
    );
    fs::write(root.join("state.json"), "invalid").unwrap();
    assert!(super::execution_policy::run_execution_policy(home.path(), "root").is_err());
}

#[test]
fn execution_policy_history_keeps_only_the_selected_subtree_with_each_pinned_recipe() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let first = run(home.path(), "first", Some(("root", &root)));
    let second = run(home.path(), "second", Some(("root", &root)));
    let nested = run(home.path(), "nested", Some(("first", &first)));
    let bad = run(home.path(), "bad", Some(("root", &root)));
    let source = run(home.path(), "source", None);
    history_invoke(&source, json!({"mode": "any"}));
    history_invoke(&first, json!({"mode": "loopback"}));
    history_invoke(&second, json!({"mode": "any"}));
    history_invoke(&nested, json!({"mode": "none"}));
    fs::write(bad.join("state.json"), "invalid").unwrap();
    edit_json(&root.join("state.json"), |state| {
        state["lineage"] = json!({"mode":"replay","root_run_id":"root","source_run_id":"source"});
    });
    child_execution(&root, "root", 1, "first");
    child_execution(&root, "root", 2, "first");
    child_execution(&root, "root", 3, "second");
    let report = history(home.path(), "root");
    let ids = |report: &Value| {
        report["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| run["run_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&report), ["root", "bad", "first", "nested", "second"]);
    assert_eq!(report["completeness"], "partial");
    assert!(has_gap(&report, "bad", "invalid_record"));
    assert_eq!(
        report["runs"][2]["steps"][0]["resolved"]["network"]["mode"],
        "loopback"
    );
    assert_eq!(report["runs"][3]["parent_run_id"], "first");
    assert_eq!(
        report["runs"][4]["steps"][0]["resolved"]["network"]["mode"],
        "any"
    );
    let selected = history(home.path(), "first");
    assert_eq!(ids(&selected), ["first", "nested"]);
    assert_eq!(selected["completeness"], "complete");
}

#[test]
fn execution_policy_history_legacy_modes_and_unsaved_defaults_stay_unknown() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    history_invoke(&root, Value::Null);
    for (trusted, local, recording) in [
        (None, None, Value::Null),
        (Some(false), Some(false), json!("disabled")),
        (Some(true), None, json!("enabled")),
        (None, Some(true), json!("enabled")),
    ] {
        for path in [root.join("state.json"), root.join("provenance.json")] {
            edit_json(&path, |record| {
                for (key, value) in [
                    ("trusted_execution_mode", trusted),
                    ("local_only_mode", local),
                ] {
                    if let Some(value) = value {
                        record[key] = json!(value);
                    } else {
                        record.as_object_mut().unwrap().remove(key);
                    }
                }
            });
        }
        let report = history(home.path(), "root");
        let context = &report["runs"][0]["context"];
        assert_eq!(context["recording_mode"], recording);
        assert_eq!(context["local_only_mode"], json!(local));
        assert!(context["runtime_mode"].is_null());
        assert!(context["transfer_recording"].is_null());
        let step = &report["runs"][0]["steps"][0];
        assert!(step["resolved"]["network"].is_null());
        assert!(step["resolved"]["filesystem"].is_null());
        assert_eq!(step["attempts"], json!([]));
        assert_eq!(report["completeness"], "complete");
    }

    let provenance = root.join("provenance.json");
    let state = root.join("state.json");
    for path in [&provenance, &state] {
        edit_json(path, |value| {
            value["transfer_recording"] = json!("always");
            value["runtime_mode"] = json!("governed");
            value["policy_profile"] = json!("allowlist");
            value["capability_enforcement"] = json!("enforced");
        });
    }
    edit_json(&provenance, |value| {
        value["external_transfer_summary"]["count"] = json!(1)
    });
    let report = history(home.path(), "root");
    assert_eq!(report["completeness"], "complete");
    assert_eq!(report["runs"][0]["context"]["recording_mode"], "enabled");
    assert_eq!(report["runs"][0]["context"]["transfer_recording"], "always");
    assert_eq!(report["runs"][0]["context"]["runtime_mode"], "governed");
    assert_eq!(report["runs"][0]["context"]["policy_profile"], "allowlist");
    assert_eq!(
        report["runs"][0]["context"]["capability_enforcement"],
        "enforced"
    );

    edit_json(&provenance, |value| {
        value["local_only_mode"] = json!(false);
        value["runtime_mode"] = json!("standalone");
        value.as_object_mut().unwrap().remove("transfer_recording");
    });
    let report = history(home.path(), "root");
    let context = &report["runs"][0]["context"];
    assert!(context["local_only_mode"].is_null());
    assert!(context["runtime_mode"].is_null());
    assert!(context["transfer_recording"].is_null());
    assert!(context["recording_mode"].is_null());
    assert_eq!(report["gaps"].as_array().unwrap().len(), 1);
    assert!(has_gap(&report, "root", "mode_conflict"));
}

#[test]
fn transfer_tree_files_conflict_with_saved_disabled_or_local_only_mode() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    transfer(&root, "root", 1);
    for (local, mode) in [(false, "disabled"), (true, "enabled")] {
        for path in [root.join("state.json"), root.join("provenance.json")] {
            edit_json(&path, |value| {
                value["trusted_execution_mode"] = json!(false);
                value["local_only_mode"] = json!(local);
            });
        }
        let summary = report(home.path(), "root");
        assert_eq!(summary["total_count"], 1);
        assert_eq!(summary["runs"][0]["recording_mode"], mode);
        assert!(has_gap(&summary, "root", "mode_conflict"));
    }
}
