// SPDX-License-Identifier: MPL-2.0

use super::{SENTINEL, edit_json, run, sha256, snapshot, success, transfer, write_json};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use transist_protocol::NetworkPolicy;

const BROKER_FILE: &str = "transist_runtime_invoke_evidence.json";

fn policy() -> Value {
    json!({
        "mode": "managed", "allow_hosts": ["api.example.com", "cdn.example.com"],
        "allow_ports": [443], "tls_required": true, "max_redirects": 0
    })
}

fn tunnels() -> Value {
    let policy: NetworkPolicy = serde_json::from_value(policy()).unwrap();
    json!(policy.tunnel_capabilities().unwrap())
}

fn configure(root: &Path, with_cleanup: bool) {
    let recipe = root.join("recipe.yaml");
    edit_json(&recipe, |recipe| {
        let step = json!({
            "id": "step",
            "execution": {
                "kind": "invoke", "adapter": "process", "plugin": "fixture",
                "action": "fetch", "execution_kind": "direct"
            },
            "network_policy": policy(),
            "effective_network_policy": policy(),
            "effective_network_policy_source": "step"
        });
        recipe["steps"][1] = step.clone();
        recipe["capabilities_persisted"] = json!(true);
        recipe["capabilities"] = json!({ "step": tunnels() });
        if with_cleanup {
            let mut cleanup = step;
            cleanup["id"] = json!("cleanup");
            cleanup["when"] = json!(["success"]);
            recipe["cleanup"] = json!([cleanup]);
            recipe["capabilities"]["cleanup"] = tunnels();
        }
    });
    edit_json(&root.join("state.json"), |state| {
        state["recipe_snapshot"]["sha256"] = json!(sha256(&fs::read(recipe).unwrap()));
        if with_cleanup {
            let mut step = state["steps"]["step"].clone();
            step["step_id"] = json!("cleanup");
            state["cleanup"] = json!({
                "trigger": "success", "state": "succeeded", "steps": { "cleanup": step }
            });
        }
    });
}

fn pairs(api: u64, cdn: u64) -> Value {
    json!([
        { "host": "api.example.com", "port": 443, "connections": api },
        { "host": "cdn.example.com", "port": 443, "connections": cdn }
    ])
}

fn denials(attempts: u64) -> Value {
    json!({
        "authority": attempts, "hello": 2 * attempts, "address": 3 * attempts, "limit": 4 * attempts
    })
}

fn record(
    root: &Path,
    run_id: &str,
    step_id: &str,
    execution: u32,
    (api, cdn): (u64, u64),
) -> PathBuf {
    let relative = format!("artifacts/{step_id}/execution_{execution:03}/evidence/{BROKER_FILE}");
    let path = root.join(&relative);
    let invoke_id = format!("invoke-{run_id}-{step_id}-{execution}");
    write_json(
        &path,
        &json!({
            "schema": "transist.runtime.invoke_evidence.v1",
            "run_id": run_id, "workflow_id": "wf", "step_id": step_id, "execution": execution,
            "invoke_id": invoke_id, "adapter_kind": "process", "action": "fetch",
            "managed_egress": {
                "backend": "bwrap", "complete": true,
                "connected_by_pair": pairs(api, cdn), "denied_by_reason": denials(1)
            }
        }),
    );
    let bytes = fs::read(&path).unwrap();
    let digest = sha256(&bytes);
    let mut network = policy();
    network["source"] = json!("step");
    write_json(
        &root.join(format!(
            "step_executions/{step_id}/execution_{execution:03}.json"
        )),
        &json!({
            "run_id": run_id, "step_id": step_id, "execution": execution, "status": "success",
            "request": {
                "type": "tep.invoke.request.v1", "protocol_version": "1",
                "invoke_id": invoke_id, "run_id": run_id, "workflow_id": "wf",
                "step": { "id": step_id, "execution": execution },
                "adapter_kind": "process", "action": "fetch",
                "paths": { "run_root": "", "artifacts_dir": "", "evidence_dir": "", "workspace_dir": "" },
                "requested_capabilities": tunnels(),
                "policy": { "network": network }
            },
            "result": {
                "type": "tep.invoke.result.v1", "protocol_version": "1",
                "invoke_id": invoke_id, "run_id": run_id, "step_id": step_id, "execution": execution,
                "status": "success",
                "evidence": [{ "path": relative, "sha256": digest, "bytes": bytes.len() }],
                "timing": { "duration_ms": 1, "started_at": "2026-01-01T00:00:00Z",
                            "finished_at": "2026-01-01T00:00:01Z" }
            }
        }),
    );
    edit_json(&root.join("state.json"), |state| {
        let count = state["executions"][step_id].as_u64().unwrap_or_default();
        let count = json!(count.max(u64::from(execution)));
        state["executions"][step_id] = count.clone();
        let step = if step_id == "cleanup" {
            &mut state["cleanup"]["steps"][step_id]
        } else {
            &mut state["steps"][step_id]
        };
        step["executions"] = count;
        step["status"] = json!("succeeded");
    });
    path
}

#[test]
fn execution_policy_export_omits_request_secrets_but_keeps_verified_counts() {
    let repo = super::support::TestRepo::new();
    let root = run(&repo.home_dir, "root", None);
    configure(&root, false);
    record(&root, "root", "step", 1, (2, 0));
    edit_json(
        &root.join("step_executions/step/execution_001.json"),
        |entry| {
            entry["request"]["metadata"] = json!({"provider_kind":"local", "token":SENTINEL});
            entry["request"]["policy"]["auth_context"] = json!({"password":SENTINEL});
            entry["result"]["output"] = json!({"debug":SENTINEL});
        },
    );
    // success() rejects the sentinel anywhere in JSON, including embedded Markdown.
    let export: Value = serde_json::from_str(&success(
        &repo.home_dir,
        &repo.repo_root,
        &["--format", "json", "runs", "evidence", "export", "root"],
    ))
    .unwrap();
    let attempt = &export["execution_policy"]["runs"][0]["steps"][0]["attempts"][0];
    assert_eq!(attempt["provider_kind"], "local");
    assert_eq!(attempt["managed_egress"]["connected_by_pair"], pairs(2, 0));
}

fn read_reports(home: &Path, workspace: &Path, run_id: &str) -> Value {
    let home_before = snapshot(home);
    let workspace_before = snapshot(workspace);
    let transfers: Value = serde_json::from_str(&success(
        home,
        workspace,
        &["--format", "json", "runs", "show", run_id, "--transfers"],
    ))
    .unwrap();
    let export: Value = serde_json::from_str(&success(
        home,
        workspace,
        &["--format", "json", "runs", "evidence", "export", run_id],
    ))
    .unwrap();
    let markdown = success(home, workspace, &["runs", "evidence", "export", run_id]);
    assert_eq!(
        export["markdown"].as_str().unwrap().trim_end(),
        markdown.trim_end()
    );
    assert_eq!(transfers, export["run_tree_transfer_summary"]);
    assert_eq!(transfers["run_id"], run_id);
    assert_eq!(snapshot(home), home_before);
    assert_eq!(snapshot(workspace), workspace_before);
    export
}

type Attempt = (&'static str, &'static str, u32, Option<(u64, u64)>);

fn assert_broker_report(
    export: &Value,
    (api, cdn): (u64, u64),
    expected: &[Attempt],
    gaps: &Value,
) {
    let broker = &export["managed_egress_summary"];
    let complete = gaps.as_array().unwrap().is_empty();
    let completeness = if complete { "complete" } else { "partial" };
    let total = complete.then_some(api + cdn);
    let total_label = total.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    let verified = expected
        .iter()
        .filter(|attempt| attempt.3.is_some())
        .count() as u64;
    assert_eq!(broker["run_id"], export["run_id"]);
    assert_eq!(broker["completeness"], completeness);
    assert_eq!(broker["verified_connections"], api + cdn);
    assert_eq!(broker["total_connections"], json!(total));
    assert_eq!(broker["connected_by_pair"], pairs(api, cdn));
    assert_eq!(broker["denied_by_reason"], denials(verified));
    assert_eq!(&broker["gaps"], gaps);

    let markdown = export["markdown"].as_str().unwrap();
    let (_, markdown) = markdown.split_once("## Managed egress\n").unwrap();
    assert!(markdown.contains(&format!("Completeness: `{completeness}`")));
    assert!(markdown.contains(&format!("Verified connections: **{}**", api + cdn)));
    assert!(markdown.contains(&format!("Total managed connections: **{total_label}**")));
    assert!(markdown.contains(&format!("`api.example.com:443`: {api}")));
    assert!(markdown.contains(&format!("`cdn.example.com:443`: {cdn}")));
    assert!(markdown.contains(&format!(
        "authority: {verified}, hello: {}, address: {}, limit: {}",
        verified * 2,
        verified * 3,
        verified * 4
    )));
    let (_, rows) = markdown.split_once("### Managed attempts\n").unwrap();
    let (rows, _) = rows
        .split_once("### Managed egress evidence gaps\n")
        .unwrap();
    let rows = rows.trim().lines().collect::<Vec<_>>();
    let attempts = broker["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), expected.len());
    assert_eq!(rows.len(), expected.len());
    for ((attempt, row), &(run_id, step_id, execution, counts)) in
        attempts.iter().zip(rows).zip(expected)
    {
        assert_eq!(attempt["run_id"], run_id);
        assert_eq!(attempt["step_id"], step_id);
        assert_eq!(attempt["execution"], execution);
        let (backend, rendered_counts) = match counts {
            Some((api, cdn)) => {
                assert_eq!(attempt["backend"], "bwrap");
                assert_eq!(attempt["connected_by_pair"], pairs(api, cdn));
                assert_eq!(attempt["denied_by_reason"], denials(1));
                (
                    "bwrap",
                    format!(
                        "connections={}, authority: 1, hello: 2, address: 3, limit: 4",
                        api + cdn
                    ),
                )
            }
            None => {
                assert_eq!(attempt["backend"], Value::Null);
                assert_eq!(attempt["connected_by_pair"], Value::Null);
                assert_eq!(attempt["denied_by_reason"], Value::Null);
                ("unknown", "connections=unknown, denials=unknown".to_owned())
            }
        };
        assert_eq!(
            row,
            format!(
                "- Run `{run_id}`, step `{step_id}`, execution {execution}: backend `{backend}`, {rendered_counts}"
            )
        );
    }
}

#[test]
fn managed_egress_cli_reports_selected_subtrees_without_writes() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join("sentinel.txt"), SENTINEL).unwrap();
    transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let root = run(&home, "root", None);
    let child = run(&home, "child", Some(&root));
    let sibling = run(&home, "sibling", Some(&root));
    configure(&root, false);
    configure(&child, true);
    configure(&sibling, false);
    // The selected child's own provenance includes its provider name.
    transfer(&child, 1, "fixture-provider");
    transfer(&child, 2, "fixture-provider");
    record(&root, "root", "step", 1, (4, 0));
    record(&sibling, "sibling", "step", 1, (5, 0));
    let evidence = record(&child, "child", "step", 2, (0, 2));
    record(&child, "child", "step", 1, (1, 0));
    record(&child, "child", "cleanup", 1, (0, 3));

    let mut attempts = [
        ("child", "cleanup", 1, Some((0, 3))),
        ("child", "step", 1, Some((1, 0))),
        ("child", "step", 2, Some((0, 2))),
        ("root", "step", 1, Some((4, 0))),
        ("sibling", "step", 1, Some((5, 0))),
    ];
    let complete_parent = read_reports(&home, &workspace, "root");
    let complete_child = read_reports(&home, &workspace, "child");
    assert_eq!(
        complete_child["provenance"]["external_transfer_summary"]["external_transfers"][0]["provider"],
        "fixture-provider"
    );
    assert!(!complete_parent.to_string().contains("fixture-provider"));
    let parent_transfers = &complete_parent["run_tree_transfer_summary"];
    let child_transfers = &complete_child["run_tree_transfer_summary"];
    assert_eq!(parent_transfers["completeness"], "complete");
    assert_eq!(parent_transfers["direct_count"], 0);
    assert_eq!(parent_transfers["descendant_count"], 2);
    assert_eq!(child_transfers["completeness"], "complete");
    assert_eq!(child_transfers["direct_count"], 2);
    assert_eq!(child_transfers["descendant_count"], 0);
    assert_broker_report(&complete_parent, (10, 5), &attempts, &json!([]));
    assert_broker_report(&complete_child, (1, 5), &attempts[..3], &json!([]));

    let saved_evidence = fs::read(&evidence).unwrap();
    fs::remove_file(&evidence).unwrap();
    attempts[2].3 = None;
    let missing = json!({
        "run_id": "child", "step_id": "step", "execution": 2,
        "code": "missing_record", "source": "broker"
    });
    let parent = read_reports(&home, &workspace, "root");
    let selected_child = read_reports(&home, &workspace, "child");
    assert_eq!(&parent["run_tree_transfer_summary"], parent_transfers);
    assert_eq!(
        &selected_child["run_tree_transfer_summary"],
        child_transfers
    );
    let gaps = json!([missing]);
    assert_broker_report(&parent, (10, 3), &attempts, &gaps);
    assert_broker_report(&selected_child, (1, 3), &attempts[..3], &gaps);
    for export in [&parent, &selected_child] {
        assert!(
            export["markdown"]
                .as_str()
                .unwrap()
                .contains("- Run `child`, step `step`, execution 2: `missing_record` (`broker`)")
        );
    }

    fs::write(evidence, saved_evidence).unwrap();
    attempts[2].3 = Some((0, 2));
    fs::write(sibling.join("state.json"), b"invalid synthetic state").unwrap();
    let parent = read_reports(&home, &workspace, "root");
    assert_eq!(
        parent["run_tree_transfer_summary"]["completeness"],
        "partial"
    );
    assert_eq!(parent["run_tree_transfer_summary"]["descendant_count"], 2);
    let gaps = json!([{
        "run_id": "sibling", "step_id": null, "execution": null,
        "code": "invalid_record", "source": "state"
    }]);
    assert_broker_report(&parent, (5, 5), &attempts[..4], &gaps);
    assert!(
        parent["markdown"]
            .as_str()
            .unwrap()
            .contains("- Run `sibling`: `invalid_record` (`state`)")
    );
    assert_eq!(read_reports(&home, &workspace, "child"), complete_child);
}
