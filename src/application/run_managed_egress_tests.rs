// SPDX-License-Identifier: MPL-2.0
//! Synthetic on-disk runs for read-only managed egress export.
use crate::application::runs::execution::export_run_evidence;
use crate::application::runs::transfers::{
    RunTreeTransferSummary,
    execution_policy::build_execution_policy,
    read_run_tree, run_tree_transfer_summary,
    tests::{history, run},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
use transist_protocol::NetworkPolicy;

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn write_json(path: &Path, value: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(value).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, &bytes).unwrap();
    bytes
}

fn policy() -> Value {
    json!({
        "mode": "managed", "allow_hosts": ["api.example.com", "cdn.example.com"],
        "allow_ports": [443], "tls_required": true, "max_redirects": 0
    })
}

fn tunnels() -> Value {
    let network: NetworkPolicy = serde_json::from_value(policy()).unwrap();
    json!(network.tunnel_capabilities().unwrap())
}

fn configure(root: &Path, recording_enabled: bool, cleanup: bool) {
    let mut recipe = read_json(&root.join("recipe.yaml"));
    let mut step = json!({
        "id": "step",
        "execution": {
            "kind": "invoke", "adapter": "process", "plugin": "fixture",
            "action": "fetch", "execution_kind": "direct"
        },
        "network_policy": policy(),
        "effective_network_policy": policy(),
        "effective_network_policy_source": "step"
    });
    recipe["capabilities_persisted"] = json!(true);
    recipe["capabilities"] = json!({ "step": tunnels() });
    let state_path = root.join("state.json");
    let mut state = read_json(&state_path);
    if cleanup {
        step["when"] = json!(["success"]);
        recipe["steps"].as_array_mut().unwrap().pop();
        recipe["cleanup"] = json!([step]);
        let step_state = state["steps"]
            .as_object_mut()
            .unwrap()
            .remove("step")
            .unwrap();
        state["cleanup"] = json!({
            "trigger": "success", "state": "succeeded", "steps": { "step": step_state }
        });
    } else {
        recipe["steps"][1] = step;
    }
    let bytes = write_json(&root.join("recipe.yaml"), &recipe);
    state["recipe_snapshot"]["sha256"] = json!(hex::encode(Sha256::digest(bytes)));
    state["trusted_execution_mode"] = json!(recording_enabled);
    state["local_only_mode"] = json!(false);
    write_json(&state_path, &state);
    let provenance_path = root.join("provenance.json");
    let mut provenance = read_json(&provenance_path);
    provenance["trusted_execution_mode"] = json!(recording_enabled);
    write_json(&provenance_path, &provenance);
}

fn record(root: &Path, id: &str, execution: u32, counts: Option<(u64, u64, bool)>) {
    let relative = format!(
        "artifacts/step/execution_{execution:03}/evidence/transist_runtime_invoke_evidence.json"
    );
    let invoke_id = format!("invoke-{id}-{execution}");
    let refs = counts.map_or_else(Vec::new, |(api, cdn, complete)| {
        let bytes = write_json(
            &root.join(&relative),
            &json!({
                "schema": "transist.runtime.invoke_evidence.v1",
                "run_id": id, "workflow_id": "wf", "step_id": "step", "execution": execution,
                "invoke_id": invoke_id, "adapter_kind": "process", "action": "fetch",
                "managed_egress": {
                    "backend": "bwrap", "complete": complete,
                    "connected_by_pair": [
                        { "host": "api.example.com", "port": 443, "connections": api },
                        { "host": "cdn.example.com", "port": 443, "connections": cdn }
                    ],
                    "denied_by_reason": { "authority": 1, "hello": 2, "address": 3, "limit": 4 },
                    "diagnostics": {
                        "malformed": 0, "authentication": 0, "not_allowlisted": 1, "omitted": 0,
                        "denied_by_pair": [{"host": "blocked.example.com", "port": 443, "count": 1}],
                        "limits": {"capacity": 3, "dns_timeout": 1}
                    }
                }
            }),
        );
        vec![json!({
            "path": relative, "sha256": hex::encode(Sha256::digest(&bytes)), "bytes": bytes.len()
        })]
    });
    let mut network = policy();
    network["source"] = json!("step");
    write_json(
        &root.join(format!(
            "step_executions/step/execution_{execution:03}.json"
        )),
        &json!({
            "run_id": id, "step_id": "step", "execution": execution, "status": "success",
            "request": {
                "type": "tep.invoke.request.v1", "protocol_version": "1",
                "invoke_id": invoke_id, "run_id": id, "workflow_id": "wf",
                "step": { "id": "step", "execution": execution },
                "adapter_kind": "process", "action": "fetch",
                "paths": { "run_root": "", "artifacts_dir": "", "evidence_dir": "", "workspace_dir": "" },
                "requested_capabilities": tunnels(),
                "policy": { "network": network }
            },
            "result": {
                "type": "tep.invoke.result.v1", "protocol_version": "1",
                "invoke_id": invoke_id, "run_id": id, "step_id": "step", "execution": execution,
                "status": "success", "evidence": refs,
                "timing": { "duration_ms": 1, "started_at": "2026-01-01T00:00:00Z",
                            "finished_at": "2026-01-01T00:00:01Z" }
            }
        }),
    );
}

#[test]
fn managed_egress_export_keeps_verified_siblings_and_marks_unknown_attempts() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let broken = run(home.path(), "a-broken", Some(("root", &root)));
    let child = run(home.path(), "b-healthy", Some(("root", &root)));
    fs::write(broken.join("state.json"), "invalid").unwrap();
    configure(&root, true, false);
    configure(&child, false, true);
    record(&root, "root", 1, Some((2, 1, true)));
    record(&root, "root", 2, None);
    record(&root, "root", 3, Some((50, 50, false)));
    record(&root, "root", 4, Some((50, 50, true)));
    let bad_digest =
        root.join("artifacts/step/execution_004/evidence/transist_runtime_invoke_evidence.json");
    fs::write(&bad_digest, "changed").unwrap();
    record(&child, "b-healthy", 1, Some((1, 0, true)));

    let export = export_run_evidence(home.path(), "root").unwrap();
    assert_eq!(
        export.run_tree_transfer_summary,
        Some(run_tree_transfer_summary(home.path(), "root").unwrap())
    );
    assert!(
        export
            .markdown
            .contains("Total managed connections: **unknown**")
    );
    assert!(
        export
            .markdown
            .contains("connections=unknown, denials=unknown")
    );
    assert!(export.markdown.contains("`api.example.com:443`: 3"));
    assert!(
        export
            .markdown
            .contains("Not allowlisted: `blocked.example.com:443`")
    );
    assert!(export.markdown.contains("Limit `dns_timeout`: 1"));
    assert!(
        export
            .markdown
            .contains("authority: 2, hello: 4, address: 6, limit: 8")
    );
    let summary = json!(export.managed_egress_summary.unwrap());
    assert_eq!(summary["completeness"], "partial");
    assert_eq!(summary["verified_connections"], 4);
    assert!(summary["total_connections"].is_null());
    assert_eq!(
        summary["connected_by_pair"],
        json!([
            { "host": "api.example.com", "port": 443, "connections": 3 },
            { "host": "cdn.example.com", "port": 443, "connections": 1 }
        ])
    );
    let attempts = summary["attempts"].as_array().unwrap();
    assert_eq!(attempts[0]["diagnostics"]["limits"]["capacity"], 3);
    assert_eq!(
        attempts[0]["diagnostics"]["denied_by_pair"][0]["host"],
        "blocked.example.com"
    );
    assert!(attempts[2..].iter().all(|a| a.get("diagnostics").is_none()));
    assert_eq!(
        attempts
            .iter()
            .map(|attempt| (
                attempt["run_id"].as_str().unwrap(),
                attempt["execution"].as_u64().unwrap(),
            ))
            .collect::<Vec<_>>(),
        [
            ("b-healthy", 1),
            ("root", 1),
            ("root", 2),
            ("root", 3),
            ("root", 4),
        ]
    );
    for attempt in &attempts[2..] {
        assert!(attempt["connected_by_pair"].is_null());
        assert!(attempt["denied_by_reason"].is_null());
    }
    let gaps = summary["gaps"].as_array().unwrap();
    assert_eq!(
        gaps.iter()
            .map(|gap| gap["code"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "invalid_record",
            "missing_record",
            "incomplete",
            "invalid_record"
        ]
    );
    assert_eq!(gaps[0]["run_id"], "a-broken");
    let child_summary = export_run_evidence(home.path(), "b-healthy")
        .unwrap()
        .managed_egress_summary
        .unwrap();
    assert_eq!(child_summary.total_connections, Some(1));
    assert_eq!(child_summary.attempts.len(), 1);
    assert!(child_summary.gaps.is_empty());
    assert_eq!(fs::read_to_string(bad_digest).unwrap(), "changed");
}

#[test]
fn managed_egress_complete_zero_is_independent_of_transfer_recording() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    configure(&root, false, false);
    record(&root, "root", 1, Some((0, 0, true)));
    let export = export_run_evidence(home.path(), "root").unwrap();
    assert!(export.markdown.contains("Total managed connections: **0**"));
    let mut raw = json!(export);
    assert_eq!(raw["run_tree_transfer_summary"]["completeness"], "partial");
    assert_eq!(raw["managed_egress_summary"]["completeness"], "complete");
    assert_eq!(raw["managed_egress_summary"]["total_connections"], 0);

    #[derive(Deserialize)]
    struct OldReader {
        run_tree_transfer_summary: Option<RunTreeTransferSummary>,
    }
    let old: OldReader = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(
        old.run_tree_transfer_summary,
        export.run_tree_transfer_summary
    );
    raw.as_object_mut()
        .unwrap()
        .remove("managed_egress_summary");
    let decoded: crate::RunEvidenceExport = serde_json::from_value(raw).unwrap();
    assert!(decoded.managed_egress_summary.is_none());
    assert!(json!(decoded).get("managed_egress_summary").is_none());
}

#[test]
fn managed_egress_missing_evidence_only_marks_broker_summary_partial() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    configure(&root, true, false);
    record(&root, "root", 1, None);

    let export = json!(export_run_evidence(home.path(), "root").unwrap());
    assert_eq!(
        export["run_tree_transfer_summary"]["completeness"],
        "complete"
    );
    let summary = &export["managed_egress_summary"];
    assert_eq!(summary["completeness"], "partial");
    assert_eq!(summary["verified_connections"], 0);
    assert_eq!(summary["total_connections"], Value::Null);
    assert_eq!(summary["gaps"][0]["code"], "missing_record");
}

#[test]
fn execution_policy_history_preserves_verified_broker_diagnostics_and_unknown_counts() {
    let home = tempfile::tempdir().unwrap();
    let root = run(home.path(), "root", None);
    let child = run(home.path(), "child", Some(("root", &root)));
    configure(&root, false, false);
    configure(&child, false, true);
    record(&root, "root", 1, Some((0, 0, true)));
    record(&root, "root", 2, None);
    record(&root, "root", 3, Some((50, 50, false)));
    record(&root, "root", 4, Some((50, 50, true)));
    record(&child, "child", 1, Some((2, 1, true)));
    let attempt = root.join("step_executions/step/execution_004.json");
    let mut record = read_json(&attempt);
    record["request"]["action"] = json!("different");
    write_json(&attempt, &record);

    let report = history(home.path(), "root");
    assert_eq!(report["completeness"], "partial");
    let attempts = report["runs"][0]["steps"][0]["attempts"]
        .as_array()
        .unwrap();
    assert_eq!(attempts[0]["status"], "success");
    let managed = &attempts[0]["managed_egress"];
    assert_eq!(managed["backend"], "bwrap");
    assert_eq!(
        managed["connected_by_pair"],
        json!([
            {"host":"api.example.com","port":443,"connections":0},
            {"host":"cdn.example.com","port":443,"connections":0}
        ])
    );
    assert_eq!(
        managed["denials"],
        json!({"authority":1,"hello":2,"address":3,"limit":4})
    );
    assert_eq!(
        managed["diagnostics"]["denied_by_pair"][0],
        json!({
            "host":"blocked.example.com", "port":443, "count":1
        })
    );
    assert_eq!(
        managed["diagnostics"]["limits"],
        json!({"capacity":3,"dns_timeout":1})
    );
    for attempt in &attempts[1..3] {
        assert!(attempt["managed_egress"]["connected_by_pair"].is_null());
        assert!(attempt["managed_egress"]["denials"].is_null());
        assert!(attempt["managed_egress"]["diagnostics"].is_null());
    }
    assert_eq!(attempts[2]["managed_egress"]["backend"], "bwrap");
    assert!(attempts[3]["managed_egress"].is_null());
    assert!(attempts[3]["effective"]["network"].is_null());
    let gaps = report["gaps"].as_array().unwrap();
    for (execution, source, code) in [
        (2, "broker", "missing_record"),
        (3, "broker", "incomplete"),
        (4, "broker", "invalid_record"),
        (4, "request", "invalid_record"),
    ] {
        assert!(gaps.iter().any(|gap| gap["execution"] == execution
            && gap["source"] == source
            && gap["code"] == code));
    }
    let cleanup = &report["runs"][1]["steps"][0];
    assert_eq!(cleanup["phase"], "cleanup");
    assert_eq!(
        cleanup["attempts"][0]["managed_egress"]["connected_by_pair"][0]["connections"],
        2
    );
    assert_eq!(history(home.path(), "child")["completeness"], "complete");

    let tree = read_run_tree(home.path(), "root").unwrap();
    let summary = tree.managed_egress_summary().unwrap();
    fs::remove_dir_all(root.join("artifacts")).unwrap();
    assert_eq!(json!(build_execution_policy(&tree, Some(&summary))), report);
}
