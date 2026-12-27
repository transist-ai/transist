// SPDX-License-Identifier: MPL-2.0
//! Exact document review through the production managed process adapter.

use super::{Fixture, GATE, read, verified_gate};
use std::{collections::BTreeMap, fs};
use transist::{
    GateDecision, InspectionQueryPort, ManagedEgressCompleteness, RuntimeOperatingMode,
    TransistInspectionContext, WorkflowAuthorizationStatus,
};
use transist_protocol::AdapterKind;

const CONSUMER: &str = r#"  - id: consume
    uses: process:fixture.documents/call
    network: {mode: managed, allow_hosts: [api.example.test], allow_ports: [443], tls_required: true}
    with:
      ops:
        - {path: {$document: file, access: read, reviewed_by: review}, op: read}
        - {path: {$document: response, access: write}, op: write_response}
"#;

const REPLACE: &str = r#"  - id: replace
    uses: process:fixture.documents/call
    network: {mode: none}
    with: {ops: [{path: {$document: file, access: write}, op: write, content: initial}]}
"#;

fn prepare(steps: &str) -> Fixture {
    assert!(
        transist_adapters::managed_egress_available(AdapterKind::Process),
        "this test requires the native managed sandbox and its matching launcher on Linux"
    );
    let f = Fixture::with_process_script(
        RuntimeOperatingMode::Standalone,
        Some(include_str!("managed_consumer.py")),
    );
    fs::create_dir_all(f.home.join("policy/workflow-authorizations")).unwrap();
    fs::write(
        f.home.join("config.yaml"),
        "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n  sources: [workflow-authorizations]\n",
    )
    .unwrap();
    let flow = f.flow(
        "  response: {kind: file, max_bytes: 4096}\n",
        &format!("{steps}{CONSUMER}"),
    );
    f.ctx.compile_flow_file(&flow).unwrap();
    let authorization = f
        .ctx
        .authorize_workflow("reviews@0.1.0", BTreeMap::new(), None, true)
        .unwrap();
    assert_eq!(
        authorization.status,
        WorkflowAuthorizationStatus::Applied,
        "{authorization:#?}"
    );
    f.ctx
        .prepare_workflow("reviews@0.1.0", Some("run"), BTreeMap::new())
        .unwrap_or_else(|error| {
            let report = f
                .ctx
                .workflow_validation_report("reviews@0.1.0", BTreeMap::new(), false, false)
                .unwrap();
            panic!("{error:#}: {}", serde_json::to_string(&report).unwrap())
        });
    f
}

fn assert_no_consumer(f: &Fixture, expected_startups: &str) {
    let startups = f.workspace.join("startups");
    if expected_startups.is_empty() {
        assert!(!startups.exists());
    } else {
        assert_eq!(fs::read_to_string(startups).unwrap(), expected_startups);
    }
    assert!(!f.workspace.join("observed-payload").exists());
    let heads = read(&f.run_root().join("documents/heads.json"));
    assert!(heads.get("response").is_none(), "{heads}");
}

#[test]
fn managed_consumer_reads_the_approved_payload_and_commits_one_response() {
    let f = prepare(GATE);
    assert_eq!(f.resume(), "blocked");
    assert_no_consumer(&f, "");
    let request = f.request();
    let reviewed = &request["review_documents"][0];
    let query = TransistInspectionContext::with_home(&f.workspace, &f.home);
    let approved = query
        .read_document_content("run", reviewed["revision_id"].as_str().unwrap(), None)
        .unwrap()
        .unwrap()
        .bytes;
    assert_eq!(approved, b"initial");

    f.decide(GateDecision::Approved);
    assert_eq!(f.resume(), "success", "{}", f.state());
    assert_eq!(
        fs::read(f.workspace.join("observed-payload")).unwrap(),
        approved
    );
    assert_eq!(f.state()["steps"]["consume"]["executions"], 1);
    let execution = read(
        &f.run_root()
            .join("step_executions/consume/execution_001.json"),
    );
    assert_eq!(execution["result"]["output"]["connect_status"], 200);
    let revisions = execution["document_revisions"].as_array().unwrap();
    assert_eq!(revisions.len(), 1);
    let heads = read(&f.run_root().join("documents/heads.json"));
    let response_id = heads["response"]["revision_id"].as_str().unwrap();
    assert_eq!(revisions[0]["revision_id"], response_id);
    assert_eq!(
        query
            .read_document_content("run", response_id, None)
            .unwrap()
            .unwrap()
            .bytes,
        b"response: initial"
    );

    let export = f.ctx.run_evidence_export("run").unwrap();
    let summary = export.managed_egress_summary.unwrap();
    assert_eq!(summary.completeness, ManagedEgressCompleteness::Complete);
    assert_eq!(summary.total_connections, Some(0));
    assert_eq!(summary.denied_by_reason, Default::default());
    assert_eq!(summary.attempts.len(), 1);
    assert_eq!(summary.attempts[0].step_id, "consume");
    assert_eq!(summary.attempts[0].execution, 1);
}

#[test]
fn managed_consumer_does_not_dispatch_without_approval() {
    let f = prepare(&verified_gate());
    assert_eq!(f.resume(), "failed");
    let state = f.state();
    assert!(
        state["steps"]["consume"]["last_result"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sign-off was skipped"),
        "{state}"
    );
    assert_no_consumer(&f, "");
}

#[test]
fn managed_consumer_does_not_dispatch_for_an_unreviewed_identical_revision() {
    let f = prepare(&format!("{GATE}{REPLACE}"));
    assert_eq!(f.resume(), "blocked");
    assert_no_consumer(&f, "");
    let request = f.request();
    let reviewed = &request["review_documents"][0];
    f.decide(GateDecision::Approved);
    assert_eq!(f.resume(), "failed");
    let state = f.state();
    assert_eq!(
        state["steps"]["replace"]["last_result"]["status"],
        "success"
    );
    assert!(
        state["steps"]["consume"]["last_result"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not covered"),
        "{state}"
    );
    let heads = read(&f.run_root().join("documents/heads.json"));
    assert_ne!(heads["file"]["revision_id"], reviewed["revision_id"]);
    assert_eq!(heads["file"]["blob"]["sha256"], reviewed["blob"]["sha256"]);
    // Only the replacement's deferred probe and invoke started.
    assert_no_consumer(&f, "started\nstarted\n");
}
