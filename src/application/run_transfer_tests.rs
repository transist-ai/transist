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
