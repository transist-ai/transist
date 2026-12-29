// SPDX-License-Identifier: MPL-2.0

use super::{EvidenceReadCode, LocalInspectionStore, ManagedEgressScan, RECIPE, STATE_JSON};
use crate::run_paths::{plan_run_locator, resolve_run_root, write_run_locator};
use crate::run_store::bytes_digest;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use transist_core::{
    CleanupPhaseState, KernelRunSnapshot, PersistedCleanupRecord, PersistedRunRecord,
};
use transist_protocol::{CleanupTrigger, NetworkPolicy, Recipe};

fn network() -> Value {
    json!({
        "mode": "managed",
        "allow_hosts": ["api.example.com"],
        "allow_ports": [443, 8443],
        "tls_required": true,
        "max_redirects": 0
    })
}

fn tunnels() -> Value {
    serde_json::to_value(
        serde_json::from_value::<NetworkPolicy>(network())
            .unwrap()
            .tunnel_capabilities()
            .unwrap(),
    )
    .unwrap()
}

fn fixture(home: &Path) -> PathBuf {
    let locator = plan_run_locator(home, "run-1", None).unwrap();
    write_run_locator(home, &locator).unwrap();
    let root = resolve_run_root(home, "run-1").unwrap();
    let step = |id, adapter| {
        let mut authored = network();
        authored["allow_ports"] = json!([8443, 443]);
        json!({
            "id": id,
            "execution": {
                "kind": "invoke",
                "adapter": adapter,
                "plugin": "fixture",
                "action": "invoke",
                "execution_kind": "direct"
            },
            "network_policy": authored,
            "effective_network_policy": network(),
            "effective_network_policy_source": "step"
        })
    };
    let mut cleanup = step("cleanup", "mcp");
    cleanup["when"] = json!(["success"]);
    let recipe = serde_json::from_value::<Recipe>(json!({
        "schema": "transist.recipe.v1",
        "workflow": {"id": "wf", "version": "v1"},
        "steps": [step("main", "process"), {
            "id": "ordinary",
            "execution": {"kind": "control", "primitive": "gate"}
        }],
        "cleanup": [cleanup],
        "capabilities_persisted": true,
        "capabilities": {"main": tunnels(), "cleanup": tunnels()}
    }))
    .unwrap();
    let state = PersistedRunRecord::from_snapshot(
        KernelRunSnapshot::new("run-1", "wf", "v1", &["main".into(), "ordinary".into()]),
        None,
        None,
        BTreeMap::new(),
        0,
        1,
        1,
    );
    let mut state = json!(state);
    state["executions"] = json!({"main": 3, "ordinary": 1});
    let mut cleanup = PersistedCleanupRecord::new(
        CleanupTrigger::Success,
        &["cleanup".into()],
        CleanupPhaseState::Succeeded,
    );
    cleanup.steps.get_mut("cleanup").unwrap().executions = 1;
    state["cleanup"] = json!(cleanup);
    let recipe = yaml_serde::to_string(&recipe).unwrap();
    state["recipe_snapshot"] = json!({"path": RECIPE, "sha256": bytes_digest(recipe.as_bytes())});
    write_json(&root.join(STATE_JSON), &state);
    fs::write(root.join(RECIPE), recipe).unwrap();
    root
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn evidence_path(root: &Path, step: &str, ordinal: u32) -> PathBuf {
    root.join(format!(
        "artifacts/{step}/execution_{ordinal:03}/evidence/transist_runtime_invoke_evidence.json"
    ))
}

fn payload(step: &str, ordinal: u32, adapter: &str, complete: bool) -> Value {
    json!({
        "schema": "transist.runtime.invoke_evidence.v1",
        "run_id": "run-1",
        "workflow_id": "wf",
        "step_id": step,
        "execution": ordinal,
        "invoke_id": format!("invoke-{step}-{ordinal}"),
        "adapter_kind": adapter,
        "action": "invoke",
        "managed_egress": {
            "backend": if adapter == "mcp" { "bwrap" } else { "sandbox_exec" },
            "connected_by_pair": [
                {"host": "api.example.com", "port": 443, "connections": 2},
                {"host": "api.example.com", "port": 8443, "connections": 0}
            ],
            "denied_by_reason": {"authority": 1, "hello": 0, "address": 0, "limit": 0},
            "complete": complete
        }
    })
}

fn execution_path(root: &Path, step: &str, ordinal: u32) -> PathBuf {
    root.join(format!(
        "step_executions/{step}/execution_{ordinal:03}.json"
    ))
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn commit(root: &Path, step: &str, ordinal: u32, adapter: &str, value: &Value) {
    let path = evidence_path(root, step, ordinal);
    write_json(&path, value);
    let bytes = fs::read(&path).unwrap();
    let mut network = network();
    network["source"] = json!("step");
    let invoke_id = format!("invoke-{step}-{ordinal}");
    write_json(
        &execution_path(root, step, ordinal),
        &json!({
            "run_id": "run-1",
            "step_id": step,
            "execution": ordinal,
            "status": "success",
            "request": {
                "type": "tep.invoke.request.v1",
                "protocol_version": "1",
                "run_id": "run-1",
                "workflow_id": "wf",
                "step": {"id": step, "execution": ordinal},
                "invoke_id": invoke_id,
                "adapter_kind": adapter,
                "action": "invoke",
                "paths": {"run_root": "", "artifacts_dir": "", "evidence_dir": "", "workspace_dir": ""},
                "requested_capabilities": tunnels(),
                "policy": {"network": network}
            },
            "result": {
                "type": "tep.invoke.result.v1",
                "protocol_version": "1",
                "run_id": "run-1",
                "step_id": step,
                "execution": ordinal,
                "invoke_id": invoke_id,
                "status": "success",
                "timing": {"duration_ms": 1, "started_at": "0", "finished_at": "1"},
                "evidence": [{
                    "path": path,
                    "sha256": bytes_digest(&bytes),
                    "bytes": bytes.len()
                }]
            }
        }),
    );
}

fn scan(home: &Path) -> ManagedEgressScan {
    LocalInspectionStore::new(home)
        .read_run_evidence("run-1")
        .unwrap()
        .scan_managed_egress()
}

#[test]
fn managed_egress_counts_cleanup_and_reports_missing_and_incomplete_attempts() {
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("old-home");
    let root = fixture(&old);
    commit(
        &root,
        "cleanup",
        1,
        "mcp",
        &payload("cleanup", 1, "mcp", true),
    );
    commit(
        &root,
        "main",
        1,
        "process",
        &payload("main", 1, "process", false),
    );
    commit(
        &root,
        "main",
        3,
        "process",
        &payload("main", 3, "process", true),
    );
    // An interrupted record has no committed result, even if a file exists.
    let path = execution_path(&root, "main", 3);
    let mut record = read_json(&path);
    record["status"] = json!("interrupted");
    record["result"] = Value::Null;
    write_json(&path, &record);

    let moved = temp.path().join("moved-home");
    fs::rename(old, &moved).unwrap();
    let scan = scan(&moved);
    assert_eq!(
        scan.attempts
            .iter()
            .map(|attempt| (
                attempt.step_id.as_str(),
                attempt.execution,
                attempt.evidence.as_ref().map(|value| value.complete),
            ))
            .collect::<Vec<_>>(),
        [
            ("cleanup", 1, Some(true)),
            ("main", 1, Some(false)),
            ("main", 2, None),
            ("main", 3, None),
        ]
    );
    let cleanup = scan.attempts[0].evidence.as_ref().unwrap();
    assert_eq!(cleanup.connected_by_pair[0].connections, 2);
    assert_eq!(cleanup.denied_by_reason.authority, 1);
    assert_eq!(scan.issues.len(), 2);
    assert!(scan.issues.iter().all(|issue| {
        issue.step_id.as_deref() == Some("main") && issue.code == EvidenceReadCode::MissingRecord
    }));
    let root = resolve_run_root(&moved, "run-1").unwrap();
    assert!(!execution_path(&root, "main", 2).exists());
    assert_eq!(read_json(&execution_path(&root, "main", 3)), record);
}

#[test]
fn managed_egress_rejects_tampered_bytes_identity_policy_and_pairs() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let root = fixture(home);
    commit(
        &root,
        "cleanup",
        1,
        "mcp",
        &payload("cleanup", 1, "mcp", true),
    );
    let original = payload("main", 1, "process", true);
    for (field, value) in [
        ("invoke_id", json!("foreign-invoke")),
        ("step_id", json!("cleanup")),
        ("execution", json!(2)),
    ] {
        let mut changed = original.clone();
        changed[field] = value;
        commit(&root, "main", 1, "process", &changed);
        assert_invalid_main(home);
    }

    let mut changed = original.clone();
    changed["managed_egress"]["connected_by_pair"][1]["port"] = json!(443);
    commit(&root, "main", 1, "process", &changed);
    assert_invalid_main(home);

    for (host, count) in [("bad\nheader.example", 1), ("blocked.example", 2)] {
        let mut changed = original.clone();
        changed["managed_egress"]["diagnostics"] = json!({
            "malformed": 0, "authentication": 0, "not_allowlisted": 1, "omitted": 0,
            "denied_by_pair": [{"host": host, "port": 443, "count": count}],
            "limits": {}
        });
        commit(&root, "main", 1, "process", &changed);
        assert_invalid_main(home);
    }

    commit(&root, "main", 1, "process", &original);
    let path = evidence_path(&root, "main", 1);
    changed = original.clone();
    changed["managed_egress"]["denied_by_reason"]["authority"] = json!(9);
    write_json(&path, &changed);
    assert_invalid_main(home);

    commit(&root, "main", 1, "process", &original);
    let path = execution_path(&root, "main", 1);
    let mut record = read_json(&path);
    record["request"]["policy"]["network"]["tls_required"] = json!(false);
    write_json(&path, &record);
    assert_invalid_main(home);

    commit(&root, "main", 1, "process", &original);
    let mut record = read_json(&path);
    record["result"]["invoke_id"] = json!("foreign-result-invoke");
    write_json(&path, &record);
    assert_invalid_main(home);

    record["status"] = json!("failed");
    record["result"]["status"] = json!("failed");
    record["result"]["invoke_id"] = json!("failed_run-1_main_1");
    write_json(&path, &record);
    assert!(scan(home).attempts[1].evidence.is_some());
}

#[test]
fn managed_egress_requires_the_checked_recipe() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let root = fixture(home);
    commit(
        &root,
        "main",
        1,
        "process",
        &payload("main", 1, "process", true),
    );
    let path = root.join(RECIPE);
    let mut recipe = fs::read_to_string(&path).unwrap();
    recipe.push_str("# changed since the recipe was pinned\n");
    fs::write(&path, recipe.as_bytes()).unwrap();

    let scan = scan(home);
    assert!(scan.attempts.is_empty());
    assert_eq!(scan.issues.len(), 1);
    assert_eq!(scan.issues[0].step_id, None);
    assert_eq!(scan.issues[0].execution, None);
    assert_eq!(scan.issues[0].code, EvidenceReadCode::InvalidRecord);
    assert_eq!(fs::read_to_string(path).unwrap(), recipe);
}

fn assert_invalid_main(home: &Path) {
    let scan = scan(home);
    assert!(scan.attempts[0].evidence.is_some());
    assert_eq!(scan.attempts[1].step_id, "main");
    assert_eq!(scan.attempts[1].execution, 1);
    assert!(scan.attempts[1].evidence.is_none());
    assert!(scan.issues.iter().any(|issue| {
        issue.step_id.as_deref() == Some("main")
            && issue.execution == Some(1)
            && issue.code == EvidenceReadCode::InvalidRecord
    }));
}

#[test]
fn managed_egress_does_not_read_plugin_substitutes_or_uncommitted_files() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let root = fixture(home);
    let value = payload("main", 1, "process", true);
    commit(&root, "main", 1, "process", &value);
    let canonical = evidence_path(&root, "main", 1);
    let substitute = canonical.with_file_name("000_transist_runtime_invoke_evidence.json");
    write_json(&substitute, &value);
    let path = execution_path(&root, "main", 1);
    let mut record = read_json(&path);
    record["result"]["evidence"][0]["path"] = json!(substitute);
    write_json(&path, &record);

    let scan = scan(home);
    let attempt = scan
        .attempts
        .iter()
        .find(|attempt| attempt.step_id == "main" && attempt.execution == 1)
        .expect("main execution 1");
    assert!(attempt.evidence.is_none());
    assert!(scan.issues.iter().any(|issue| {
        issue.step_id.as_deref() == Some("main")
            && issue.execution == Some(1)
            && issue.code == EvidenceReadCode::MissingRecord
    }));
    assert!(canonical.exists());
}

#[cfg(unix)]
#[test]
fn managed_egress_rejects_symlink_even_with_matching_reference_and_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let root = fixture(home);
    commit(
        &root,
        "cleanup",
        1,
        "mcp",
        &payload("cleanup", 1, "mcp", true),
    );
    commit(
        &root,
        "main",
        1,
        "process",
        &payload("main", 1, "process", true),
    );
    let canonical = evidence_path(&root, "main", 1);
    let outside = home.join("outside.json");
    fs::rename(&canonical, &outside).unwrap();
    std::os::unix::fs::symlink(outside, canonical).unwrap();
    assert_invalid_main(home);
}
