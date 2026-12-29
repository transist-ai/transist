// SPDX-License-Identifier: MPL-2.0

use super::{LocalInspectionStore, TransferFileIssueCode};
use crate::run_paths::{plan_run_locator, resolve_run_root, write_run_locator};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use transist_core::{KernelRunSnapshot, PersistedRunRecord};

fn fixture(home: &Path) -> PathBuf {
    let locator = plan_run_locator(home, "run-1", None).unwrap();
    write_run_locator(home, &locator).unwrap();
    let root = resolve_run_root(home, "run-1").unwrap();
    fs::create_dir_all(&root).unwrap();
    let state = PersistedRunRecord::from_snapshot(
        KernelRunSnapshot::new("run-1", "wf", "v1", &["step".into()]),
        None,
        None,
        BTreeMap::new(),
        0,
        1,
        1,
    );
    write_json(&root.join("state.json"), &json!(state));
    root
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn transfer_path(ordinal: u32) -> String {
    format!(
        "artifacts/step/execution_{ordinal:03}/evidence/transist_external_transfer_{ordinal}.json"
    )
}

fn transfer(ordinal: u32) -> Value {
    json!({
        "schema": "transist.external_transfer.v1",
        "run_id": "run-1",
        "step_id": "step",
        "execution": ordinal,
        "timestamp_ms": 1,
        "adapter_kind": "process",
        "provider": "not-the-plugin-id",
        "provider_kind": "external",
        "redaction_applied": false,
        "policy_decision": {"allowed": true, "mode": "trusted_execution"}
    })
}

fn ledger_entry(ordinal: u32) -> Value {
    json!({
        "step_id": "step",
        "evidence_path": transfer_path(ordinal),
        "adapter_kind": "process",
        "provider": "not-the-plugin-id",
        "provider_kind": "external",
        "timestamp_ms": 1
    })
}

fn provenance(root: &Path, entries: Vec<Value>) {
    write_json(
        &root.join("provenance.json"),
        &json!({
            "schema": "transist.run_provenance.v1",
            "run_id": "run-1",
            "workflow_id": "wf",
            "workflow_version": "v1",
            "workflow_signature_verified": true,
            "workflow_trust_decision": "verified",
            "trusted_execution_mode": true,
            "policy_decision": {"allowed": true, "mode": "trusted_execution"},
            "decision": "allowed",
            "created_at_ms": 1,
            "external_transfer_summary": {
                "count": entries.len(),
                "external_transfers": entries
            }
        }),
    );
}

fn execution(root: &Path, ordinal: u32, request_step: &str, references: &[u32]) {
    let refs = references
        .iter()
        .map(|&reference| {
            json!({
                "path": format!("/old-home/runs/run_run-1/{}", transfer_path(reference)),
                "sha256": "historic",
                "bytes": 1
            })
        })
        .collect::<Vec<_>>();
    write_json(
        &root.join(format!("step_executions/step/execution_{ordinal:03}.json")),
        &json!({
            "run_id": "run-1",
            "step_id": "step",
            "execution": ordinal,
            "status": "failed",
            "request": {
                "type": "tep.invoke.request.v1",
                "protocol_version": "1",
                "invoke_id": "invoke",
                "run_id": "run-1",
                "workflow_id": "wf",
                "step": {"id": request_step, "execution": ordinal},
                "adapter_kind": "process",
                "action": "invoke-action",
                "paths": {"run_root": "", "artifacts_dir": "", "evidence_dir": "", "workspace_dir": ""},
                "metadata": {"plugin_id": "pinned-plugin"}
            },
            "result": {
                "type": "tep.invoke.result.v1",
                "protocol_version": "1",
                "invoke_id": "invoke",
                "run_id": "run-1",
                "step_id": "step",
                "execution": ordinal,
                "status": "failed",
                "timing": {
                    "duration_ms": 1,
                    "started_at": "2026-01-01T00:00:00Z",
                    "finished_at": "2026-01-01T00:00:01Z"
                },
                "evidence": refs
            }
        }),
    );
}

#[test]
fn transfer_tests_saved_recording_flags_preserve_explicit_contract() {
    let home = tempfile::tempdir().unwrap();
    let root = fixture(home.path());
    provenance(&root, vec![]);
    let store = LocalInspectionStore::new(home.path());
    let legacy = store.read_run_evidence("run-1").unwrap();
    assert_eq!(legacy.state_mode.transfer_recording, None);
    assert_eq!(legacy.provenance.unwrap().1.transfer_recording, None);
    for name in ["state.json", "provenance.json"] {
        let path = root.join(name);
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["transfer_recording"] = json!("always");
        write_json(&path, &value);
    }
    let marked = store.read_run_evidence("run-1").unwrap();
    assert_eq!(
        marked.state_mode.transfer_recording,
        Some(transist_core::TransferRecording::Always)
    );
    assert_eq!(
        marked.provenance.unwrap().1.transfer_recording,
        Some(transist_core::TransferRecording::Always)
    );
}

#[test]
fn transfer_files_count_retries_before_ledger_finalization_and_use_exact_request() {
    let home = tempfile::tempdir().unwrap();
    let root = fixture(home.path());
    write_json(&root.join(transfer_path(1)), &transfer(1));
    write_json(&root.join(transfer_path(2)), &transfer(2));
    execution(&root, 1, "step", &[1]);
    execution(&root, 2, "wrong-step", &[2]);
    provenance(&root, vec![ledger_entry(1)]);

    let evidence = LocalInspectionStore::new(home.path())
        .read_run_evidence("run-1")
        .unwrap();
    assert!(evidence.provenance.is_ok());
    assert_eq!(evidence.executions["step"].len(), 2);
    let scan = evidence.scan_transfer_files();
    assert_eq!(scan.dispatches.len(), 2);
    assert_eq!(
        scan.dispatches[0].plugin_id.as_deref(),
        Some("pinned-plugin")
    );
    assert_eq!(scan.dispatches[0].action.as_deref(), Some("invoke-action"));
    assert_eq!(scan.dispatches[1].plugin_id, None);
    assert_eq!(scan.dispatches[1].action, None);
    assert_eq!(scan.dispatches[1].evidence_path, transfer_path(2));
    assert!(
        scan.issues
            .iter()
            .any(|issue| issue.code == TransferFileIssueCode::LedgerMismatch)
    );
}

#[test]
fn transfer_files_report_absent_and_invalid_files_without_losing_siblings() {
    let home = tempfile::tempdir().unwrap();
    let root = fixture(home.path());
    write_json(&root.join(transfer_path(1)), &transfer(1));
    for (ordinal, field, value) in [
        (3, "schema", json!("future")),
        (4, "execution", json!(5)),
        (5, "provider_kind", json!("local")),
        (
            6,
            "policy_decision",
            json!({"allowed": false, "mode": "trusted_execution"}),
        ),
    ] {
        let mut record = transfer(ordinal);
        record[field] = value;
        write_json(&root.join(transfer_path(ordinal)), &record);
    }
    let mut stale = ledger_entry(1);
    stale["provider"] = json!("stale-provider");
    provenance(&root, vec![ledger_entry(1), ledger_entry(2), stale]);
    execution(&root, 2, "step", &[2]);

    let evidence = LocalInspectionStore::new(home.path())
        .read_run_evidence("run-1")
        .unwrap();
    let scan = evidence.scan_transfer_files();
    assert_eq!(scan.dispatches.len(), 1);
    assert_eq!(scan.dispatches[0].plugin_id, None);
    for (ordinal, code) in [
        (2, TransferFileIssueCode::MissingFile),
        (3, TransferFileIssueCode::InvalidFile),
        (4, TransferFileIssueCode::InvalidFile),
        (5, TransferFileIssueCode::InvalidFile),
        (6, TransferFileIssueCode::InvalidFile),
    ] {
        assert!(
            scan.issues
                .iter()
                .any(|issue| issue.execution == Some(ordinal) && issue.code == code)
        );
    }
    assert!(
        scan.issues
            .iter()
            .any(|issue| issue.code == TransferFileIssueCode::LedgerMismatch)
    );
}

#[cfg(unix)]
#[test]
fn transfer_files_never_follow_links_or_noncanonical_references() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let root = fixture(home.path());
    let target = home.path().join("outside.json");
    write_json(&target, &transfer(2));
    let link = root.join(transfer_path(2));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(target, link).unwrap();
    let mut escape = ledger_entry(1);
    escape["evidence_path"] = json!(format!("../{}", transfer_path(1)));
    provenance(&root, vec![escape, ledger_entry(2)]);

    let evidence = LocalInspectionStore::new(home.path())
        .read_run_evidence("run-1")
        .unwrap();
    let scan = evidence.scan_transfer_files();
    assert!(scan.dispatches.is_empty());
    assert!(scan.issues.iter().any(|issue| {
        issue.execution == Some(2) && issue.code == TransferFileIssueCode::InvalidFile
    }));
    assert!(
        scan.issues
            .iter()
            .any(|issue| issue.code == TransferFileIssueCode::LedgerMismatch)
    );
}
