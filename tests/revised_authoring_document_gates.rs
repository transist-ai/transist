// SPDX-License-Identifier: MPL-2.0
//! Contract C: immutable review content, current lexical decisions and pre-probe enforcement.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use transist::{
    GateDecision, GateDecisionInput, RuntimeOperatingMode, TransistContext, init_home_dir_with_mode,
};

const GATE: &str = "  - id: review\n    control: control.gate.manual\n    with: {gate_id: operator-review, review_documents: [file]}\n";
const CONSUME: &str = "  - id: consume\n    uses: process:fixture.documents/call\n    with: {ops: [{path: {$document: file, access: read, reviewed_by: review}, op: read, content: initial}]}\n";

#[test]
fn gate_split_signoff_skips_in_standalone_but_does_not_authorize_reviewed_consumers() {
    for reviewed in [false, true] {
        let f = Fixture::new();
        let gate = GATE.replace("control.gate.manual", "control.gate.signoff");
        let consumer = if reviewed {
            CONSUME.to_owned()
        } else {
            CONSUME.replace(", reviewed_by: review", "")
        };
        let flow = f.flow("", &format!("{gate}{consumer}"));
        f.ctx.compile_flow_file(&flow).unwrap();
        f.ctx
            .prepare_workflow("reviews@0.1.0", Some("run"), BTreeMap::new())
            .unwrap();
        let report = f.ctx.run_started_run("run").unwrap();
        assert_eq!(report.status, if reviewed { "failed" } else { "success" });
        let state = f.state();
        let output = &state["steps"]["review"]["last_result"]["output"];
        assert_eq!(output["gate_mode_skip"], "standalone");
        for name in [
            "decision",
            "actor",
            "reason",
            "gate_authorization_request_bytes",
            "applied_gate_request_id",
        ] {
            assert!(output.get(name).is_none(), "{output}");
        }
        assert!(!f.run_root().join("gates/accepted").exists());
        assert!(!f.run_root().join("gates/history").exists());
        assert!(!f.home.join("policy/approvers.json").exists());
        if !reviewed {
            assert_eq!(state["steps"]["consume"]["executions"], 1);
        } else {
            assert!(
                state["steps"]["consume"]["last_result"]["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("sign-off was skipped")
            );
            assert!(!f.workspace.join("startups").exists());
            assert_eq!(f.ctx.runs_resume("run").unwrap().status, "failed");
            assert_eq!(f.state()["steps"]["review"]["executions"], 1);
            assert!(!f.workspace.join("startups").exists());
        }
    }
}

#[path = "document_gate_loop_cap_routing/mod.rs"]
mod loop_cap_routing;

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(
        target_os = "linux",
        target_arch = "x86_64",
        any(target_env = "gnu", target_env = "musl")
    )
))]
#[path = "revised_authoring_document_gates/managed.rs"]
mod managed;

#[test]
fn managed_document_paths_remain_process_only() {
    let f = Fixture::new();
    for (adapter, network) in [
        ("http", ""),
        (
            "mcp",
            "    network: {mode: managed, allow_hosts: [api.example.test], allow_ports: [443], tls_required: true}\n",
        ),
    ] {
        let consumer = CONSUME.replace("uses: process:", &format!("uses: {adapter}:"));
        let flow = f.flow("", &format!("{GATE}{consumer}{network}"));
        let error = f.ctx.compile_flow_file(&flow).unwrap_err();
        assert!(
            format!("{error:#}").contains("$document bindings support process invoke actions only"),
            "{adapter}: {error:#}"
        );
    }
    assert!(f.ctx.runs_list().unwrap().is_empty());
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    workspace: PathBuf,
    ctx: TransistContext,
}
impl Fixture {
    fn new() -> Self {
        Self::with_mode(RuntimeOperatingMode::Standalone)
    }
    fn governed() -> Self {
        Self::with_mode(RuntimeOperatingMode::Governed)
    }
    fn with_mode(mode: RuntimeOperatingMode) -> Self {
        Self::with_process_script(mode, None)
    }
    fn with_process_script(mode: RuntimeOperatingMode, process_script: Option<&str>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let home = root.join("home");
        let workspace = root.join("workspace");
        fs::create_dir(&workspace).unwrap();
        init_home_dir_with_mode(&home, mode).unwrap();
        let ctx = TransistContext::with_home(&workspace, &home);
        let plugin = root.join("plugin");
        fs::create_dir(&plugin).unwrap();
        for name in [
            "plugin.yaml",
            "plugin.py",
            "input.json",
            "strict.json",
            "typed.json",
            "output.json",
        ] {
            fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(".agents/testing/e2e_suites/managed-documents/plugin")
                    .join(name),
                plugin.join(name),
            )
            .unwrap();
        }
        if let Some(script) = process_script {
            fs::write(plugin.join("plugin.py"), script).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(plugin.join("plugin.py"), fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        if mode == RuntimeOperatingMode::Governed {
            let key = root.join("workload.key");
            let public = root.join("workload.pub");
            transist_admin::generate_key("fixture-workload", &key).unwrap();
            transist_admin::export_public_key(&key, &public).unwrap();
            transist::import_trust_root_file(&home, &public).unwrap();
            transist_admin::sign_plugin(&plugin, &key, &transist::signature_sidecar_path(&plugin))
                .unwrap();
            ctx.install_plugin_dir_with_trust(&plugin, true).unwrap();
            fs::write(
                home.join("policy/workflows/reviews.yaml"),
                r#"schema: transist.policy_fragment.v1
grant_sets:
  fixture-approvals:
    capabilities:
      - capability: approval
        resource: reviews/operator-review
        operations: [request, decide]
      - capability: approval
        resource: reviews/feedback
        operations: [request, decide]
      - capability: approval
        resource: reviews-module-child/operator-review
        operations: [request, decide]
workflow_grants:
  - workflow: reviews@0.1.0
    use: [fixture-approvals]
"#,
            )
            .unwrap();
        } else {
            ctx.install_plugin_file(&plugin.join("plugin.yaml"))
                .unwrap();
        }
        Self {
            _temp: temp,
            root,
            home,
            workspace,
            ctx,
        }
    }
    fn flow(&self, extra: &str, steps: &str) -> PathBuf {
        let path = self.root.join("workflow.yaml");
        fs::write(&path, format!("schema: transist.flow.v1\nid: reviews\nversion: 0.1.0\nplugins: {{fixture.documents: 0.1.0}}\nworkspace: {{path: '{}', access: full}}\ndocuments:\n  file: {{kind: file, max_bytes: 4096, initial: initial}}\n  missing: {{kind: file, max_bytes: 4096}}\n  tree: {{kind: tree, max_bytes: 4096, max_files: 3}}\n{extra}steps:\n{steps}", self.workspace.display())).unwrap();
        path
    }
    fn start(&self, extra: &str, steps: &str) {
        let flow = self.flow(extra, steps);
        let key = self.root.join("workload.key");
        if key.exists() {
            let source = fs::read_to_string(&flow).unwrap();
            fs::write(&flow, format!("network: {{mode: none}}\n{source}")).unwrap();
            transist_admin::sign_workflow(&flow, &key, &transist::signature_sidecar_path(&flow))
                .unwrap();
        }
        self.ctx.compile_flow_file(&flow).unwrap();
        if key.exists() {
            self.ctx
                .authorize_workflow("reviews@0.1.0", BTreeMap::new(), None, true)
                .unwrap();
        }
        self.ctx
            .prepare_workflow("reviews@0.1.0", Some("run"), BTreeMap::new())
            .unwrap_or_else(|error| {
                panic!(
                    "{error:#}; validation: {}",
                    serde_json::to_string(
                        &self
                            .ctx
                            .workflow_validation_report(
                                "reviews@0.1.0",
                                BTreeMap::new(),
                                false,
                                false
                            )
                            .unwrap()
                    )
                    .unwrap()
                )
            });
        assert_eq!(self.ctx.run_started_run("run").unwrap().status, "blocked");
    }
    fn run_root(&self) -> PathBuf {
        self.ctx.run_root("run").unwrap()
    }
    fn state(&self) -> Value {
        read(&self.run_root().join("state.json"))
    }
    fn request(&self) -> Value {
        self.state()["steps"]["review"]["last_result"]["output"]["review_request"].clone()
    }
    fn decide(&self, decision: GateDecision) {
        self.ctx
            .record_gate_decision_with_input("run", None, decision, self.review_input())
            .unwrap();
    }
    fn review_input(&self) -> GateDecisionInput {
        GateDecisionInput {
            review_id: self.ctx.current_feedback_review_id("run").unwrap(),
            review_request_id: self
                .ctx
                .current_document_review_request("run")
                .unwrap()
                .map(|request| request.id()),
            ..input()
        }
    }
    fn history(&self) -> PathBuf {
        fs::read_dir(self.run_root().join("gates/history"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    }
    fn resume(&self) -> String {
        self.ctx.run_started_run("run").unwrap().status
    }
}
fn input() -> GateDecisionInput {
    GateDecisionInput {
        actor: Some("fixture-reviewer".into()),
        reason: Some("offline test decision".into()),
        ..Default::default()
    }
}
fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn write(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn verified_gate() -> String {
    GATE.replace("control.gate.manual", "control.gate.signoff")
}

#[test]
fn gate_remediation_recovers_feedback_reset_with_or_without_active_record() {
    for (nested, remove) in [(false, false), (false, true), (true, false), (true, true)] {
        let f = Fixture::new();
        let loop_step = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}]\n      until: 'steps.review.out.decision == \"approved\"'\n      max_iters: 3\n";
        let owner = if nested {
            fs::write(f.root.join("child.yaml"), format!("schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n{loop_step}{GATE}{CONSUME}")).unwrap();
            f.start(
                "modules: {child: {path: child.yaml}}\n",
                "  - id: child\n    module: child\n",
            );
            "run__child"
        } else {
            f.start("", &format!("{loop_step}{GATE}{CONSUME}"));
            "run"
        };
        let run_root = f.ctx.run_root(owner).unwrap();
        let state = || read(&run_root.join("state.json"));
        f.decide(GateDecision::RequestChanges);
        transist_core::set(transist_core::FAULT_GATE_LOOP_RESET);
        let interrupted = f.ctx.run_started_run(owner);
        transist_core::clear();
        assert!(interrupted.is_err());
        assert_eq!(state()["steps"]["review"]["executions"], 1);
        assert!(state()["pending_feedback_cleanup"]["review"].is_string());
        let active = run_root.join("gates/operator-review.json");
        assert!(active.exists());
        if remove {
            fs::remove_file(&active).unwrap();
        }
        assert_eq!(f.resume(), "blocked");
        assert_eq!(state()["steps"]["review"]["executions"], 2);
        assert!(state().get("pending_feedback_cleanup").is_none());
        assert!(!active.exists());
        assert_eq!(
            fs::read_dir(run_root.join("gates/history"))
                .unwrap()
                .count(),
            1
        );
    }
}

#[test]
fn gate_evidence_export_reverifies_receipt_on_each_read() {
    let f = Fixture::governed();
    f.start("", &(verified_gate() + CONSUME));
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
    f.ctx.record_signed_gate_decision(&signed).unwrap();
    assert_eq!(f.resume(), "success");
    let before = gate_split_version_snapshot(&f.home);
    assert!(
        f.ctx
            .run_evidence_export("run")
            .unwrap()
            .markdown
            .contains("verified sign-off")
    );
    assert_eq!(gate_split_version_snapshot(&f.home), before);
    let path = fs::read_dir(f.run_root().join("gates/accepted"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_gate_evidence_export_rejects_bad_receipt(&f, &path, &["run"]);
}

fn assert_gate_evidence_export_rejects_bad_receipt(f: &Fixture, path: &Path, selections: &[&str]) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let assert_rejected = |expected: &str| {
        let before = gate_split_version_snapshot(&f.home);
        for &selected in selections {
            let error = f.ctx.run_evidence_export(selected).unwrap_err();
            assert!(
                format!("{error:#}").contains(expected),
                "{selected}: {error:#}"
            );
            assert_eq!(gate_split_version_snapshot(&f.home), before);
        }
    };

    let mut receipt = read(path);
    let mut signed: Value =
        serde_json::from_str(receipt["signed_decision"].as_str().unwrap()).unwrap();
    let mut signature = STANDARD
        .decode(signed["signature"].as_str().unwrap())
        .unwrap();
    signature[0] ^= 1;
    signed["signature"] = STANDARD.encode(signature).into();
    receipt["signed_decision"] = serde_json::to_string(&signed).unwrap().into();
    write(path, &receipt);
    assert_rejected("invalid signed gate receipt");

    fs::remove_file(path).unwrap();
    assert_rejected("missing receipt");
    fs::write(path, b"{}").unwrap();
    assert_rejected("invalid signed gate receipt");
}

fn gate_evidence_export_signed_child() -> (Fixture, String) {
    let f = Fixture::governed();
    let steps =
        "  - id: review\n    control: control.gate.signoff\n    with: {gate_id: operator-review}\n";
    fs::write(
        f.root.join("child.yaml"),
        format!("schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n{steps}"),
    )
    .unwrap();
    f.start(
        "modules: {child: {path: child.yaml}}\n",
        &("  - id: child\n    module: child\n".to_owned()
            + &CONSUME.replace(", reviewed_by: review", "")),
    );
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let request: Value = serde_json::from_slice(&raw).unwrap();
    let child_id = request["run_id"].as_str().unwrap().to_owned();
    assert_ne!(child_id, "run");
    let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
    f.ctx.record_signed_gate_decision(&signed).unwrap();
    assert_eq!(f.resume(), "success");
    (f, child_id)
}

#[test]
fn gate_evidence_export_nested_signed_receipt_is_always_verified() {
    let (f, child_id) = gate_evidence_export_signed_child();
    let child = f.ctx.run_root(&child_id).unwrap();
    let before = gate_split_version_snapshot(&f.home);
    for selected in ["run", child_id.as_str()] {
        let export = f.ctx.run_evidence_export(selected).unwrap();
        assert!(export.markdown.contains("verified sign-off"));
        let json = serde_json::to_value(&export).unwrap();
        assert_eq!(json["run_tree_transfer_summary"]["run_id"], selected);
        assert_eq!(gate_split_version_snapshot(&f.home), before);
    }

    let receipt = fs::read_dir(child.join("gates/accepted"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_gate_evidence_export_rejects_bad_receipt(&f, &receipt, &["run", &child_id]);
}

#[test]
fn gate_evidence_export_rebuilds_child_approval_without_provenance() {
    let (f, child_id) = gate_evidence_export_signed_child();
    let child = f.ctx.run_root(&child_id).unwrap();
    fs::remove_file(child.join("provenance.json")).unwrap();
    let before = gate_split_version_snapshot(&f.home);
    let export = f.ctx.run_evidence_export("run").unwrap();
    assert!(export.markdown.contains("verified sign-off"));
    let json = serde_json::to_value(&export).unwrap();
    let summary = &json["run_tree_transfer_summary"];
    assert_eq!(summary["completeness"], "partial");
    assert!(
        summary["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| { gap["run_id"] == child_id && gap["source"] == "provenance" })
    );
    assert_eq!(gate_split_version_snapshot(&f.home), before);
}

#[test]
fn gate_evidence_export_marks_unreadable_child_gate_evidence() {
    let (f, child_id) = gate_evidence_export_signed_child();
    let child = f.ctx.run_root(&child_id).unwrap();
    fs::write(child.join("state.json"), b"{").unwrap();
    let before = gate_split_version_snapshot(&f.home);
    let export = f.ctx.run_evidence_export("run").unwrap();
    assert!(export.markdown.contains("Gate evidence unavailable"));
    let json = serde_json::to_value(&export).unwrap();
    let summary = &json["run_tree_transfer_summary"];
    assert_eq!(summary["completeness"], "partial");
    assert!(
        summary["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|run| { run["run_id"] == child_id && run["recording_mode"] == "unknown" })
    );
    assert!(
        summary["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| { gap["run_id"] == child_id && gap["source"] == "state" })
    );
    assert_eq!(gate_split_version_snapshot(&f.home), before);
}

#[test]
fn plain_feedback_requires_one_exact_history_record_before_reentry() {
    for case in ["missing", "changed", "duplicate", "timestamp"] {
        let f = Fixture::new();
        let steps = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}]\n      until: 'steps.review.out.decision == \"approved\"'\n      max_iters: 3\n  - id: review\n    control: control.gate.manual\n";
        f.start(
            "",
            &format!("{steps}{}", CONSUME.replace(", reviewed_by: review", "")),
        );
        f.decide(GateDecision::RequestChanges);
        let active = f.run_root().join("gates/review.json");
        let mut decision = read(&active);
        match case {
            "missing" => fs::remove_file(f.history()).unwrap(),
            "duplicate" => {
                decision["decision"] = "approved".into();
                let path = transist_storage_local::run_paths::gate_decision_history_path(
                    &f.home,
                    "run",
                    "review",
                    "approved",
                    decision["decided_at_ms"].as_u64().unwrap(),
                )
                .unwrap();
                write(&path, &decision);
            }
            field => {
                if field == "changed" {
                    decision["decision"] = "approved".into();
                } else {
                    decision["decided_at_ms"] = 1.into();
                }
                write(&active, &decision);
            }
        }
        let error = f.ctx.run_started_run("run").unwrap_err();
        assert!(
            format!("{error:#}").contains("plain-feedback decision"),
            "{case}: {error:#}"
        );
        assert_eq!(f.state()["steps"]["review"]["executions"], 1);
        assert!(active.exists());
    }
}

#[test]
fn plain_feedback_reentry_refuses_an_unbound_active_decision() {
    let f = Fixture::new();
    let consume = CONSUME.replace(", reviewed_by: review", "");
    f.start(
        "",
        &format!("  - id: review\n    control: control.gate.manual\n{consume}"),
    );
    f.decide(GateDecision::Approved);
    let active = f.run_root().join("gates/review.json");
    let mut unbound = read(&active);
    unbound.as_object_mut().unwrap().remove("review_id");
    write(&active, &unbound);

    let outcome = f.ctx.run_started_run("run");
    assert!(outcome.is_err() || outcome.unwrap().status != "success");
    assert!(!f.workspace.join("startups").exists());
}

#[test]
fn plain_feedback_cannot_use_an_active_decision_before_the_first_wait() {
    let f = Fixture::new();
    let consume = CONSUME.replace(", reviewed_by: review", "");
    let flow = f.flow(
        "",
        &format!("  - id: review\n    control: control.gate.manual\n{consume}"),
    );
    f.ctx.compile_flow_file(&flow).unwrap();
    f.ctx
        .prepare_workflow("reviews@0.1.0", Some("run"), BTreeMap::new())
        .unwrap();
    let gates = f.run_root().join("gates");
    fs::create_dir_all(&gates).unwrap();
    write(
        &gates.join("review.json"),
        &serde_json::json!({
            "schema": "transist.gate_decision.v1", "run_id": "run", "step_id": "review",
            "gate_id": "review", "decision": "approved", "review_id": "run/review/1",
            "decided_at_ms": 1,
        }),
    );

    let outcome = f.ctx.run_started_run("run");
    assert!(outcome.is_err() || outcome.unwrap().status != "success");
    assert!(!f.workspace.join("startups").exists());
}

#[test]
fn plain_feedback_retry_never_resets_a_new_wait() {
    let f = Fixture::new();
    let steps = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}]\n      until: 'steps.review.out.decision == \"approved\"'\n      max_iters: 4\n  - id: review\n    control: control.gate.manual\n";
    f.start(
        "",
        &format!("{steps}{}", CONSUME.replace(", reviewed_by: review", "")),
    );
    let wait = || {
        f.state()["steps"]["review"]["last_result"]["output"]["review_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let submit = |id| {
        f.ctx.record_gate_decision_with_input(
            "run",
            None,
            GateDecision::RequestChanges,
            GateDecisionInput {
                review_id: id,
                ..input()
            },
        )
    };
    let original = wait();
    submit(Some(original.clone())).unwrap();
    let active = f.run_root().join("gates/review.json");
    let original_decision = read(&active);
    // A crash can publish history without publishing the active decision.
    fs::remove_file(&active).unwrap();
    submit(Some(original.clone())).unwrap();
    assert_eq!(read(&active), original_decision);
    assert_eq!(f.resume(), "blocked");
    let next = wait();
    assert_ne!(original, next);
    let gates = f.ctx.inspection().list_gates("run").unwrap().unwrap();
    let gate = &gates[0];
    assert_eq!(gate.status, "blocked");
    assert!(
        gate.decision.is_none(),
        "previous review decision is not current"
    );
    assert_eq!(gate.decision_history.len(), 1);
    assert_eq!(gate.decision_history[0].state, "request_changes");
    assert!(
        submit(Some(original))
            .unwrap_err()
            .to_string()
            .contains("stale feedback review")
    );
    assert!(
        submit(None)
            .unwrap_err()
            .to_string()
            .contains("requires --review-id")
    );
    assert_eq!(wait(), next);
    assert_eq!(
        fs::read_dir(f.run_root().join("gates/history"))
            .unwrap()
            .count(),
        1
    );
    submit(Some(next)).unwrap();
    assert_eq!(f.resume(), "blocked");
    assert_eq!(
        fs::read_dir(f.run_root().join("gates/history"))
            .unwrap()
            .count(),
        2
    );
    let executions = f.state()["steps"]["review"]["executions"].clone();
    write(&active, &original_decision);
    let outcome = f.ctx.run_started_run("run");
    assert!(outcome.is_err() || outcome.unwrap().status == "blocked");
    assert_eq!(f.state()["steps"]["review"]["executions"], executions);
}

#[test]
fn central_gate_audit_exports_signed_evidence_without_keys_or_contents() {
    for outcome in [
        transist::GateOutcome::Approved,
        transist::GateOutcome::Rejected,
    ] {
        let f = Fixture::governed();
        f.start("", &(verified_gate() + CONSUME));
        let snapshot = || {
            serde_json::to_value(
                f.ctx
                    .central_gate_snapshot(&transist::InspectionSnapshotRequest {
                        run_id: "run".into(),
                        source_id: "synthetic-gate-source".into(),
                        workspace_id: "synthetic-workspace".into(),
                        tree_version: 1,
                        ..Default::default()
                    })
                    .unwrap()
                    .unwrap(),
            )
            .unwrap()
        };
        let pending = snapshot();
        let request = f.ctx.gate_authorization_request("run", None).unwrap();
        let signed = sign_gate(&f, &request, outcome);
        let receipt = f.ctx.record_signed_gate_decision(&signed).unwrap().value;
        let accepted = snapshot();
        assert_ne!(pending["tree_fingerprint"], accepted["tree_fingerprint"]);
        let visit = &accepted["runs"][0]["gates"][0]["audit"]["visits"][0];
        assert_eq!(visit["request"].as_str().unwrap().as_bytes(), request);
        assert_eq!(
            visit["signed_decision"].as_str().unwrap().as_bytes(),
            signed
        );
        assert_eq!(visit["decision"]["actor"], "test-reviewer");
        assert_eq!(visit["decision"]["reason"], "reviewed");
        assert_eq!(visit["verified"]["key_id"], receipt.approver.key.key_id);
        assert_eq!(
            visit["verified"]["grant"]["decision"],
            serde_json::json!(outcome)
        );
        assert!(
            !accepted
                .to_string()
                .contains(&receipt.approver.key.public_key)
        );
        assert!(!accepted.to_string().contains("\"content\""));
        if let Some(dir) = std::env::var_os("TRANSIST_GENERATE_GATE_AUTHORIZATION_FIXTURES") {
            write(
                &PathBuf::from(dir).join(format!("central-{outcome:?}.json")),
                &accepted,
            );
        }
    }
}

#[test]
fn extended_snapshot_omits_local_review_ids_from_all_projections() {
    let f = Fixture::new();
    let consume = CONSUME.replace(", reviewed_by: review", "");
    f.start(
        "",
        &format!("  - id: review\n    control: control.gate.manual\n{consume}"),
    );
    let id = f.ctx.current_feedback_review_id("run").unwrap().unwrap();
    let snapshot = f
        .ctx
        .inspection_snapshot(&transist::InspectionSnapshotRequest {
            run_id: "run".into(),
            source_id: "fixture".into(),
            workspace_id: "fixture".into(),
            tree_version: 1,
            sync_policy: Some(transist::SyncPolicyConfig {
                mode: transist::SyncPolicyMode::Extended,
                include_run_detail_full: true,
                include_gate_request_summary: true,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap()
        .unwrap();
    let json = serde_json::to_value(snapshot).unwrap();
    assert!(
        json["runs"][0]["run_detail_summary"]["run_detail_full"]["blocked_gates"][0].is_object()
    );
    assert!(!json.to_string().contains(&id));
    assert!(!json.to_string().contains("\"review_id\""));
}

#[test]
fn feedback_inspection_uses_activation_even_when_timestamps_go_backwards() {
    for documents in [false, true] {
        let f = Fixture::new();
        let repeat = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}]\n      until: 'steps.review.out.decision == \"approved\"'\n      max_iters: 3\n";
        let gate = if documents {
            GATE
        } else {
            "  - id: review\n    control: control.gate.manual\n"
        };
        let consume = CONSUME.replace(", reviewed_by: review", "");
        f.start("", &format!("{repeat}{gate}{consume}"));
        for (decision, timestamp, status) in [
            (GateDecision::RequestChanges, 2000, "blocked"),
            (GateDecision::RequestChanges, 2000, "blocked"),
            (GateDecision::Approved, 1000, "success"),
        ] {
            f.ctx
                .record_gate_decision_with_input(
                    "run",
                    None,
                    decision,
                    GateDecisionInput {
                        decided_at_ms: Some(timestamp),
                        ..f.review_input()
                    },
                )
                .unwrap();
            assert_eq!(f.resume(), status);
        }
        let gates = f.ctx.inspection().list_gates("run").unwrap().unwrap();
        assert_eq!(gates[0].decision_history.len(), 3);
        assert_eq!(gates[0].decision_history.last().unwrap().state, "approved");
        assert_eq!(gates[0].decision.as_ref().unwrap().state, "approved");
    }
}

#[test]
fn completed_plain_feedback_requires_matching_history() {
    let f = Fixture::new();
    let consume = CONSUME.replace(", reviewed_by: review", "");
    f.start(
        "",
        &format!("  - id: review\n    control: control.gate.manual\n{consume}"),
    );
    f.decide(GateDecision::Approved);
    assert_eq!(f.resume(), "success");
    let history = f.history();
    let mut changed = read(&history);
    changed["reason"] = "different".into();
    write(&history, &changed);
    assert!(f.ctx.inspection().list_gates("run").is_err());
    fs::remove_file(history).unwrap();
    assert!(f.ctx.inspection().list_gates("run").is_err());
}

#[test]
fn document_feedback_rejects_an_action_from_a_previous_review() {
    let f = Fixture::new();
    let repeat = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}]\n      until: 'steps.review.out.decision == \"approved\"'\n      max_iters: 3\n";
    f.start("", &format!("{repeat}{GATE}{CONSUME}"));
    let original = f.review_input();
    f.decide(GateDecision::RequestChanges);
    assert_eq!(f.resume(), "blocked");
    let current = f.review_input();
    assert_ne!(original.review_request_id, current.review_request_id);
    let submit = |input| {
        f.ctx
            .record_gate_decision_with_input("run", None, GateDecision::Approved, input)
    };
    assert!(
        submit(input())
            .unwrap_err()
            .to_string()
            .contains("requires --review-request-id")
    );
    assert!(
        submit(original)
            .unwrap_err()
            .to_string()
            .contains("stale document review request")
    );
    assert!(!f.run_root().join("gates/operator-review.json").exists());
    assert!(!f.workspace.join("startups").exists());
    submit(current).unwrap();
    assert_eq!(f.resume(), "success");
}

#[test]
fn gate_split_operator_walkthrough_waits_or_skips_before_the_marker() {
    let loop_and_gate = r#"  - id: repeat
    control: control.noop
    loop:
      body: [{ref: feedback}]
      until: 'steps.feedback.out.decision == "approved"'
      max_iters: 3
  - id: feedback
    control: control.gate.manual
"#;
    for mode in [
        RuntimeOperatingMode::Governed,
        RuntimeOperatingMode::Standalone,
    ] {
        let f = Fixture::with_mode(mode);
        let marker = CONSUME.replace(", reviewed_by: review", "");
        f.start("", &format!("{loop_and_gate}{}{marker}", verified_gate()));
        let review = f
            .ctx
            .request_changes_current_gate_with_input(
                "run",
                GateDecisionInput {
                    review_id: f.ctx.current_feedback_review_id("run").unwrap(),
                    reason: Some("review the draft again".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(review.status, "blocked");
        let next = f
            .ctx
            .approve_current_gate_with_input(
                "run",
                GateDecisionInput {
                    review_id: f.state()["steps"]["feedback"]["last_result"]["output"]["review_id"]
                        .as_str()
                        .map(str::to_owned),
                    ..Default::default()
                },
            )
            .unwrap();
        if mode == RuntimeOperatingMode::Governed {
            assert_eq!(next.status, "blocked");
            assert!(!f.workspace.join("startups").exists());
            let raw = f.ctx.gate_authorization_request("run", None).unwrap();
            let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
            f.ctx.record_signed_gate_decision(&signed).unwrap();
            assert_eq!(f.resume(), "success");
        } else {
            assert_eq!(next.status, "success");
            assert!(!f.run_root().join("gates/accepted").exists());
        }
        assert_eq!(f.state()["steps"]["consume"]["executions"], 1);
        let gates = f.ctx.inspection().list_gates("run").unwrap().unwrap();
        let signoff = gates
            .iter()
            .find(|gate| gate.gate_id == "operator-review")
            .unwrap();
        if mode == RuntimeOperatingMode::Governed {
            assert!(signoff.decision.as_ref().unwrap().verified.is_some());
        } else {
            assert_eq!(signoff.status, format!("skipped_{}", mode.as_str()));
            assert!(signoff.decision.is_none());
            assert!(signoff.decision_history.is_empty());
            let provenance = read(&f.run_root().join("provenance.json"));
            assert_eq!(provenance["signoff_mode_skips"]["review"], mode.as_str());
        }
    }
}

#[test]
fn gate_split_feedback_records_optional_fields_and_all_outcomes() {
    for (outcome, reason, status) in [
        (GateDecision::Approved, None, "success"),
        (GateDecision::Rejected, Some("   "), "failed"),
        (
            GateDecision::RequestChanges,
            Some("  revise notes  "),
            "failed",
        ),
    ] {
        let f = Fixture::new();
        f.start("", &format!("{GATE}{CONSUME}"));
        let comment = reason.map(str::to_owned);
        let supplied = outcome == GateDecision::RequestChanges;
        f.ctx
            .record_gate_decision_with_input(
                "run",
                None,
                outcome,
                GateDecisionInput {
                    reason: comment,
                    actor: supplied.then(|| "  reviewer  ".to_owned()),
                    actor_source: supplied.then(|| "flag".to_owned()),
                    review_request_id: f.review_input().review_request_id,
                    ..Default::default()
                },
            )
            .unwrap();
        let history = read(&f.history());
        let expected = supplied.then_some("revise notes");
        let fallback = transist::resolve_gate_actor_identity_in_home(&f.home).unwrap();
        assert_eq!(history.get("reason").and_then(Value::as_str), expected);
        assert_eq!(
            history.get("actor").and_then(Value::as_str),
            if supplied {
                Some("reviewer")
            } else {
                fallback.as_deref()
            }
        );
        if supplied {
            assert_eq!(history["actor_source"], "flag");
        } else if fallback.is_none() {
            assert!(history.get("actor_source").is_none());
        }
        assert!(history["decided_at_ms"].as_u64().unwrap() > 0);
        assert_eq!(f.resume(), status);
        assert!(!f.run_root().join("gates/accepted").exists());
    }
}

#[test]
fn gate_split_version_checks_installed_recipe_and_stamps_child_birth() {
    let f = Fixture::new();
    let module = f.root.join("child.yaml");
    fs::write(&module, "schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n- id: review\n  control: control.gate.manual\n").unwrap();
    f.start(
        "modules: {child: {path: child.yaml}}\n",
        &format!(
            "  - id: child\n    module: child\n{}",
            CONSUME.replace(", reviewed_by: review", "")
        ),
    );
    for id in ["run", "run__child"] {
        assert_eq!(f.ctx.persisted_recipe(id).unwrap().gate_contract_version, 1);
        assert_eq!(
            read(&f.ctx.run_root(id).unwrap().join("state.json"))["gate_contract_version"],
            1
        );
    }

    let path = f.home.join("registry/recipes/reviews-0.1.0.yaml");
    let current = fs::read_to_string(&path).unwrap();
    for legacy in [
        current.replacen("gate_contract_version: 1\n", "", 1),
        current.replace("gate_contract_version: 1", "gate_contract_version: 9"),
    ] {
        fs::write(&path, legacy).unwrap();
        let error = f
            .ctx
            .prepare_workflow("reviews@0.1.0", Some("legacy"), BTreeMap::new())
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("unsupported gate contract version"),
            "{error:#}"
        );
        assert!(!f.ctx.runs_list().unwrap().iter().any(|id| id == "legacy"));
    }
}

#[test]
fn gate_split_version_preserves_legacy_state_and_evidence() {
    for stage in ["prepared", "blocked", "self_asserted", "accepted"] {
        let f = if stage == "accepted" {
            Fixture::governed()
        } else {
            Fixture::new()
        };
        let signed_gate = verified_gate();
        let gate = if stage == "accepted" {
            &signed_gate
        } else {
            GATE
        };
        let steps = format!("{gate}{CONSUME}");
        if stage == "prepared" {
            f.ctx.compile_flow_file(&f.flow("", &steps)).unwrap();
            f.ctx
                .prepare_workflow("reviews@0.1.0", Some("run"), BTreeMap::new())
                .unwrap();
        } else {
            f.start("", &steps);
        }
        let signed = if stage == "accepted" {
            let raw = f.ctx.gate_authorization_request("run", None).unwrap();
            let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
            let receipt = f.ctx.record_signed_gate_decision(&signed).unwrap().value;
            Some((signed, receipt.verify().unwrap().0.request_id))
        } else {
            None
        };
        if stage == "self_asserted" {
            f.decide(GateDecision::Approved);
            assert_eq!(f.resume(), "success");
        }
        let state_path = f.run_root().join("state.json");
        let mut state = f.state();
        assert_eq!(
            state
                .as_object_mut()
                .unwrap()
                .remove("gate_contract_version"),
            Some(json!(1))
        );
        write(&state_path, &state);
        let before = gate_split_version_snapshot(&f.run_root());

        for error in [
            f.ctx.run_started_run("run").unwrap_err(),
            f.ctx.run_prepared_run("run").unwrap_err(),
            f.ctx.runs_resume("run").unwrap_err(),
            f.ctx.runs_replay("run", Some("replay")).unwrap_err(),
            f.ctx.runs_cleanup("run").unwrap_err(),
        ] {
            assert!(
                format!("{error:#}").contains("unsupported gate contract version"),
                "{stage}: {error:#}"
            );
        }
        if matches!(stage, "blocked" | "accepted") {
            assert!(
                f.ctx
                    .record_gate_decision_with_input("run", None, GateDecision::Approved, input())
                    .is_err()
            );
            assert!(f.ctx.gate_authorization_request("run", None).is_err());
        }
        if let Some((signed, request_id)) = signed {
            let error = f.ctx.record_signed_gate_decision(&signed).unwrap_err();
            assert!(
                format!("{error:#}").contains("unsupported gate contract version"),
                "{error:#}"
            );
            assert!(
                !f.ctx
                    .gate_authorization_evidence("run", &request_id)
                    .unwrap()
                    .is_empty()
            );
        }
        if stage == "self_asserted" {
            let ctx = TransistContext::with_home(&f.workspace, &f.home);
            let gates = ctx.inspection().list_gates("run").unwrap().unwrap();
            assert!(gates.iter().any(|gate| {
                gate.decision
                    .as_ref()
                    .is_some_and(|decision| decision.verified.is_none())
            }));
        }
        assert_eq!(
            gate_split_version_snapshot(&f.run_root()),
            before,
            "{stage}"
        );
    }
}

fn gate_split_version_snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(path: &Path, snapshot: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                visit(&entry.path(), snapshot);
            } else {
                snapshot.insert(entry.path(), fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut snapshot = BTreeMap::new();
    visit(root, &mut snapshot);
    snapshot
}

fn sign_gate(f: &Fixture, raw: &[u8], decision: transist::GateOutcome) -> Vec<u8> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use ed25519_dalek::{Signer, SigningKey};
    use transist_core::gate_authorization::{
        gate_authorization_request_digest as digest, gate_decision_signing_message,
        parse_gate_authorization_request,
    };
    use transist_protocol::gate_authorization::{
        GateDecisionPayload, SIGNED_GATE_DECISION_SCHEMA_V1 as SCHEMA, SignedGateDecision,
    };
    use transist_storage_local::approver_registry::{
        ApproverGrant, ApproverUpdate, LockedApproverRegistry,
    };
    let request = parse_gate_authorization_request(raw).unwrap();
    let key = SigningKey::from_bytes(&[129; 32]);
    let public = key.verifying_key().to_bytes();
    let key_id = digest(&public);
    let open = || LockedApproverRegistry::open(&f.home).unwrap();
    let missing = open().show("test-reviewer").is_none();
    if missing {
        open()
            .update(
                "test-reviewer",
                ApproverUpdate::Register {
                    display: "Test reviewer".into(),
                    key: transist_core::TrustRootRecord {
                        schema: transist_core::TRUST_ROOT_SCHEMA_V1.into(),
                        name: "reviewer".into(),
                        key_id: key_id.clone(),
                        public_key: STANDARD.encode(public),
                    },
                },
            )
            .unwrap();
    }
    let grant = ApproverGrant {
        workflow_id: request.workflow_id,
        workflow_version: request.workflow_version,
        gate_id: request.gate_id.clone(),
        decision,
    };
    let missing = !open()
        .show("test-reviewer")
        .unwrap()
        .grants
        .contains(&grant);
    if missing {
        open()
            .update("test-reviewer", ApproverUpdate::Grant(grant))
            .unwrap();
    }
    let payload = serde_json::to_vec(&GateDecisionPayload {
        schema: SCHEMA.into(),
        request_id: request.request_id,
        request_sha256: digest(raw),
        installation_id: request.installation_id,
        run_id: request.run_id,
        gate_id: request.gate_id,
        key_id,
        decision,
        reason: "reviewed".into(),
        signed_at_ms: 123,
    })
    .unwrap();
    let signature = key.sign(&gate_decision_signing_message(&payload));
    serde_json::to_vec(&SignedGateDecision {
        schema: SCHEMA.into(),
        payload: STANDARD.encode(payload),
        signature: STANDARD.encode(signature.to_bytes()),
    })
    .unwrap()
}

#[test]
fn gate_authorization_request_survives_restart_and_binds_home_and_run() {
    let f = Fixture::governed();
    let steps = verified_gate() + CONSUME;
    f.start("", &steps);
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let first: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(first["execution"], 1);
    assert_eq!(first["review_request"], f.request());
    assert_eq!(
        f.ctx
            .gate_authorization_request("run", Some("operator-review"))
            .unwrap(),
        raw
    );
    assert!(
        f.ctx
            .gate_authorization_request("run", Some("other"))
            .is_err()
    );
    let restarted = TransistContext::with_home(&f.workspace, &f.home);
    assert_eq!(restarted.run_started_run("run").unwrap().status, "blocked");
    assert_eq!(
        restarted.gate_authorization_request("run", None).unwrap(),
        raw
    );
    restarted
        .prepare_workflow("reviews@0.1.0", Some("other-run"), BTreeMap::new())
        .unwrap();
    assert_eq!(
        restarted.run_started_run("other-run").unwrap().status,
        "blocked"
    );
    let other: Value = serde_json::from_slice(
        &restarted
            .gate_authorization_request("other-run", None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(other["installation_id"], first["installation_id"]);
    assert_eq!(other["run_id"], "other-run");
    assert_ne!(other["request_id"], first["request_id"]);
    let independent = Fixture::governed();
    independent.start("", &steps);
    let other: Value = serde_json::from_slice(
        &independent
            .ctx
            .gate_authorization_request("run", None)
            .unwrap(),
    )
    .unwrap();
    assert_ne!(other["installation_id"], first["installation_id"]);
    assert_ne!(other["request_id"], first["request_id"]);
}

#[test]
fn gate_authorization_request_resolves_child_without_document_or_grant() {
    let f = Fixture::governed();
    let steps =
        "  - id: review\n    control: control.gate.signoff\n    with: {gate_id: operator-review}\n";
    fs::write(
        f.root.join("child.yaml"),
        format!("schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n{steps}"),
    )
    .unwrap();
    f.start(
        "modules: {child: {path: child.yaml}}\n",
        &("  - id: child\n    module: child\n".to_owned()
            + &CONSUME.replace(", reviewed_by: review", "")),
    );
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let request: Value = serde_json::from_slice(&raw).unwrap();
    let child_id = request["run_id"].as_str().unwrap();
    assert_ne!(child_id, "run");
    assert_eq!(request["step_id"], "review");
    assert!(request["review_request"].is_null());
    assert_eq!(
        f.ctx.gate_authorization_request(child_id, None).unwrap(),
        raw
    );
    assert!(!f.home.join("policy/approvers.json").exists());
}

#[test]
fn gate_authorization_request_changes_id_on_new_loop_activation() {
    let f = Fixture::governed();
    let loop_step = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}]\n      until: 'false'\n      max_iters: 3\n";
    f.start("", &(loop_step.to_owned() + &verified_gate() + CONSUME));
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let initial: Value = serde_json::from_slice(&raw).unwrap();
    assert!(
        f.ctx
            .record_gate_decision_with_input("run", None, GateDecision::RequestChanges, input())
            .is_err()
    );
    let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
    let accepted = f.ctx.record_signed_gate_decision(&signed).unwrap().value;
    assert_eq!(f.resume(), "blocked");
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let next: Value = serde_json::from_slice(&raw).unwrap();
    assert_ne!(initial["request_id"], next["request_id"]);
    assert_eq!(initial["run_id"], next["run_id"]);
    assert_eq!(initial["gate_id"], next["gate_id"]);
    assert_eq!(
        next["execution"],
        initial["execution"].as_u64().unwrap() + 2
    );
    assert_eq!(
        f.ctx.record_signed_gate_decision(&signed).unwrap().value,
        accepted
    );
    assert_eq!(f.ctx.gate_authorization_request("run", None).unwrap(), raw);
}

#[test]
fn gate_authorization_commit_recovers_approved_execution_without_reapplying() {
    for fault in [
        transist_core::FAULT_STEP_EXECUTION_RECORD,
        transist_core::FAULT_STEP_STATE_PROJECTION,
    ] {
        let f = Fixture::governed();
        f.start("", &(verified_gate() + CONSUME));
        let raw = f.ctx.gate_authorization_request("run", None).unwrap();
        let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
        let accepted = f.ctx.record_signed_gate_decision(&signed).unwrap().value;
        transist_core::set(fault);
        let interrupted = f.ctx.run_started_run("run");
        transist_core::clear();
        assert!(interrupted.is_err());
        let restarted = TransistContext::with_home(&f.workspace, &f.home);
        assert_eq!(restarted.run_started_run("run").unwrap().status, "success");
        assert_eq!(
            restarted
                .record_signed_gate_decision(&signed)
                .unwrap()
                .value,
            accepted
        );
        assert_eq!(
            fs::read_dir(f.run_root().join("gates/accepted"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(f.state()["steps"]["consume"]["executions"], 1);
    }
}

#[test]
fn gate_authorization_commit_recovers_child_and_serializes_receipts() {
    let f = Fixture::governed();
    fs::write(
        f.root.join("child.yaml"),
        format!(
            "schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n{}",
            verified_gate()
        ),
    )
    .unwrap();
    f.start(
        "modules: {child: {path: child.yaml}}\n",
        &("  - id: child\n    module: child\n".to_owned()
            + &CONSUME.replace(", reviewed_by: review", "")),
    );
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let request: Value = serde_json::from_slice(&raw).unwrap();
    let approved = sign_gate(&f, &raw, transist::GateOutcome::Approved);
    let rejected = sign_gate(&f, &raw, transist::GateOutcome::Rejected);
    let barrier = std::sync::Barrier::new(2);
    let wins = std::thread::scope(|scope| {
        let launch = |signed: Vec<u8>| {
            let barrier = &barrier;
            let context = TransistContext::with_home(&f.workspace, &f.home);
            scope.spawn(move || {
                barrier.wait();
                context
                    .record_signed_gate_decision(&signed)
                    .ok()
                    .map(|receipt| receipt.value)
            })
        };
        let a = launch(approved);
        let b = launch(rejected);
        [a.join().unwrap(), b.join().unwrap()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
    });
    assert_eq!(wins.len(), 1);
    let child = f.ctx.run_root(request["run_id"].as_str().unwrap()).unwrap();
    assert_eq!(
        fs::read_dir(child.join("gates/accepted")).unwrap().count(),
        1
    );
    let decision = wins[0].projection().unwrap().1.decision;
    let restarted = TransistContext::with_home(&f.workspace, &f.home);
    assert_eq!(
        restarted.run_started_run("run").unwrap().status,
        if decision == "approved" {
            "success"
        } else {
            "failed"
        }
    );
    assert_eq!(
        read(&child.join("state.json"))["steps"]["review"]["executions"],
        2
    );
}

#[test]
fn gate_authorization_commit_denies_revoked_grant_and_recovers_lost_reply() {
    use transist_storage_local::approver_registry::{ApproverUpdate, LockedApproverRegistry};
    use transist_storage_local::fault_injection as faults;
    let f = Fixture::governed();
    f.start("", &(verified_gate() + CONSUME));
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
    let registry = || LockedApproverRegistry::open(&f.home).unwrap();
    let grant = registry().show("test-reviewer").unwrap().grants[0].clone();
    registry()
        .update("test-reviewer", ApproverUpdate::Revoke(grant.clone()))
        .unwrap();
    assert!(f.ctx.record_signed_gate_decision(&signed).is_err());
    registry()
        .update("test-reviewer", ApproverUpdate::Grant(grant.clone()))
        .unwrap();
    let receipts = f.run_root().join("gates/accepted");
    transist_storage_local::create_dir_all_durable(&receipts).unwrap();
    faults::set(faults::FAULT_WRITE_NEW_FILE);
    let before = f.ctx.record_signed_gate_decision(&signed);
    faults::clear();
    assert!(before.is_err());
    assert_eq!(fs::read_dir(&receipts).unwrap().count(), 0);
    faults::set(faults::FAULT_GATE_AFTER_ACCEPTANCE);
    let lost = f.ctx.record_signed_gate_decision(&signed);
    faults::clear();
    assert!(lost.is_err());
    assert_eq!(fs::read_dir(&receipts).unwrap().count(), 1);
    registry()
        .update("test-reviewer", ApproverUpdate::Disable)
        .unwrap();
    assert!(f.ctx.record_signed_gate_decision(&signed).is_ok());
    assert_eq!(f.resume(), "success");
}

#[test]
fn gate_split_signoff_never_upgrades_legacy_pending_or_recorded_waits() {
    for recorded in [false, true] {
        let f = Fixture::new();
        f.start("", &(GATE.to_owned() + CONSUME));
        if recorded {
            f.decide(GateDecision::Approved);
        }
        let path = f.run_root().join("state.json");
        let mut state = read(&path);
        // Model the saved governed posture of a pre-upgrade wait. Its immutable
        // execution, review binding and (when present) old decision are unchanged.
        state["runtime_mode"] = "governed".into();
        state
            .as_object_mut()
            .unwrap()
            .remove("gate_contract_version");
        write(&path, &state);
        let before = gate_split_version_snapshot(&f.run_root());
        assert!(f.ctx.run_started_run("run").is_err());
        assert!(f.ctx.gate_authorization_request("run", None).is_err());
        assert!(
            f.ctx
                .record_gate_decision_with_input("run", None, GateDecision::Approved, input())
                .is_err()
        );
        assert_eq!(gate_split_version_snapshot(&f.run_root()), before);
        assert!(!f.workspace.join("startups").exists());
    }
}

#[test]
fn gate_authorization_export_projects_current_status_and_preserves_local_evidence() {
    use transist::{InspectionSnapshotRequest, SyncPolicyConfig, SyncPolicyMode};
    use transist_storage_local::approver_registry::{ApproverUpdate, LockedApproverRegistry};
    const CANARY: &str = "GATE_AUTH_PRIVATE_CANARY";
    let f = Fixture::governed();
    f.start("", &(verified_gate() + CONSUME));
    let build = |fixture: &Fixture, tree_version: u64, managed: bool| {
        let request = InspectionSnapshotRequest {
            run_id: "run".into(),
            source_id: "synthetic-gate-source".into(),
            workspace_id: "synthetic-workspace".into(),
            tree_version,
            produced_at_unix_ms: Some(1_800_000_000_000 + tree_version),
            sync_policy: managed.then_some(SyncPolicyConfig {
                mode: SyncPolicyMode::Extended,
                include_workflow_input_values: true,
                include_event_payloads: true,
                include_run_detail_full: true,
                include_stderr_tail: true,
                include_gate_request_summary: true,
            }),
            extensions: if managed {
                BTreeMap::from([(
                    "canary".into(),
                    transist::KernelValue::String(CANARY.into()),
                )])
            } else {
                BTreeMap::new()
            },
            ..Default::default()
        };
        let snapshot = if managed {
            fixture.ctx.managed_gate_status_snapshot(&request)
        } else {
            fixture.ctx.inspection_snapshot(&request)
        }
        .unwrap()
        .unwrap();
        serde_json::to_value(snapshot).unwrap()
    };
    let pending = build(&f, 1, true);
    assert_eq!(
        pending["runs"][0]["gates"][0]["authorization"],
        json!({"status":"pending_verified"})
    );
    let raw = f.ctx.gate_authorization_request("run", None).unwrap();
    let signed = sign_gate(&f, &raw, transist::GateOutcome::Approved);
    let receipt = f.ctx.record_signed_gate_decision(&signed).unwrap().value;
    // No scheduler changes yet: accepting the decision must change the fingerprint.
    let accepted = build(&f, 2, true);
    assert_eq!(
        accepted["runs"][0]["gates"][0]["authorization"],
        json!({"status":"accepted_verified","decision":"approved"})
    );
    assert_ne!(pending["tree_fingerprint"], accepted["tree_fingerprint"]);
    LockedApproverRegistry::open(&f.home)
        .unwrap()
        .update("test-reviewer", ApproverUpdate::Remove)
        .unwrap();
    let request_id = receipt.verify().unwrap().0.request_id;
    let raw = f
        .ctx
        .gate_authorization_evidence("run", &request_id)
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<transist_core::gate_authorization::AcceptedGateDecision>(&raw)
            .unwrap(),
        receipt
    );
    assert_eq!(f.resume(), "success");
    let unverified_home = Fixture::new();
    unverified_home.start("", &(GATE.to_owned() + CONSUME));
    unverified_home
        .ctx
        .record_gate_decision_with_input(
            "run",
            None,
            GateDecision::Approved,
            GateDecisionInput {
                reason: Some(CANARY.into()),
                ..unverified_home.review_input()
            },
        )
        .unwrap();
    // Capture the old-reader shape before consumer artifacts exist. The public
    // fixture must not contain a host's local evidence paths.
    let legacy = build(&unverified_home, 4, false);
    assert_eq!(unverified_home.resume(), "success");
    let unverified = build(&unverified_home, 3, true);
    assert_eq!(
        unverified["runs"][0]["gates"][0]["authorization"],
        json!({"status":"accepted_unverified","decision":"approved"})
    );
    assert!(
        !legacy["runs"][0]["gates"][0]
            .as_object()
            .unwrap()
            .contains_key("authorization")
    );
    assert!(!legacy.to_string().contains(f.root.to_str().unwrap()));
    assert!(
        !legacy
            .to_string()
            .contains(unverified_home.root.to_str().unwrap())
    );
    for snapshot in [&pending, &accepted, &unverified] {
        let text = snapshot.to_string();
        for forbidden in [
            CANARY,
            "test-reviewer",
            "fixture-reviewer",
            "signed_decision",
            "review_request",
            "\"run_detail_full\"",
            "approver_identity",
        ] {
            assert!(
                !text.contains(forbidden),
                "outbound snapshot contains {forbidden}"
            );
        }
    }
    if let Some(directory) = std::env::var_os("TRANSIST_GENERATE_GATE_AUTHORIZATION_FIXTURES") {
        let path = PathBuf::from(directory);
        for (name, snapshot) in [
            ("pending", pending),
            ("accepted", accepted),
            ("unverified", unverified),
            ("legacy", legacy),
        ] {
            fs::write(
                path.join(format!("{name}.json")),
                format!("{}\n", serde_json::to_string_pretty(&snapshot).unwrap()),
            )
            .unwrap();
        }
    }
}

#[test]
fn gate_authorization_commit_rejection_does_not_dispatch_consumer() {
    let f = Fixture::governed();
    f.start("", &(verified_gate() + CONSUME));
    let signed = sign_gate(
        &f,
        &f.ctx.gate_authorization_request("run", None).unwrap(),
        transist::GateOutcome::Rejected,
    );
    f.ctx.record_signed_gate_decision(&signed).unwrap();
    assert_eq!(f.resume(), "failed");
    assert!(!f.workspace.join("startups").exists());
}

#[test]
fn approval_persists_exact_request_and_allows_private_consumption() {
    let f = Fixture::new();
    f.start("", &(GATE.to_string() + CONSUME));
    let request = f.request();
    assert_eq!(request["execution"], 1);
    assert_eq!(request["review_documents"][0]["document"], "file");
    assert_eq!(request["review_documents"][0]["size_bytes"], 7);
    assert!(!f.workspace.join("startups").exists());
    f.decide(GateDecision::Approved);
    assert_eq!(read(&f.history())["review_request"], request);
    let query = transist::TransistInspectionContext::with_home(&f.workspace, &f.home);
    let gates = query.list_gates("run").unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&gates[0].decision.as_ref().unwrap().review_request).unwrap(),
        request
    );
    assert_eq!(
        serde_json::to_value(&gates[0].decision_history[0].review_request).unwrap(),
        request
    );
    assert_eq!(f.resume(), "success");
    assert_eq!(
        f.state()["steps"]["consume"]["last_result"]["output"]["seen"],
        json!(["initial"])
    );
    assert!(!f.run_root().join("gates/operator-review.json").exists());
    assert_eq!(read(&f.history())["review_request"], request);
}

#[test]
fn rejection_never_starts_the_consumer() {
    let f = Fixture::new();
    f.start("", &(GATE.to_string() + CONSUME));
    f.decide(GateDecision::Rejected);
    assert_eq!(f.resume(), "failed");
    assert!(!f.workspace.join("startups").exists());
    assert_eq!(f.state()["steps"]["consume"]["executions"], 0);
}

#[test]
fn inspection_handles_a_committed_rejection_before_the_running_projection_updates() {
    let f = Fixture::new();
    f.start("", &(GATE.to_string() + CONSUME));
    let waiting = f.state()["steps"]["review"]["last_result"].clone();
    f.decide(GateDecision::Rejected);
    assert_eq!(f.resume(), "failed");
    let settled = f.state();
    let mut in_flight = settled.clone();
    let review = &mut in_flight["steps"]["review"];
    assert_eq!(review["executions"], 2);
    review["status"] = json!("running");
    review["finished_at_ms"] = Value::Null;
    review["last_result"] = waiting;
    let path = f.run_root().join("state.json");
    write(&path, &in_flight);

    let inspection = f.ctx.inspection();
    let gates = inspection.list_gates("run").unwrap().unwrap();
    assert_eq!(gates[0].status, "pending");
    assert!(!gates[0].request_summary.contains_key("review_request"));

    write(&path, &settled);
    let gates = inspection.list_gates("run").unwrap().unwrap();
    assert_eq!(gates[0].status, "rejected");
    assert_eq!(gates[0].decision.as_ref().unwrap().state, "rejected");
}

#[test]
fn decision_retry_reconciles_history_without_replacing_or_duplicating_the_review() {
    let f = Fixture::new();
    f.start("", &(GATE.to_string() + CONSUME));
    f.decide(GateDecision::Approved);
    let history = f.history();
    let original = fs::read(&history).unwrap();
    // Simulate history committed before an interrupted active-record replacement.
    fs::remove_file(f.run_root().join("gates/operator-review.json")).unwrap();
    f.decide(GateDecision::Approved);
    assert_eq!(fs::read(&history).unwrap(), original);
    assert_eq!(
        fs::read_dir(f.run_root().join("gates/history"))
            .unwrap()
            .count(),
        1
    );
    assert!(
        f.ctx
            .record_gate_decision_with_input("run", None, GateDecision::Rejected, f.review_input())
            .is_err()
    );
    assert_eq!(f.resume(), "success");
}

#[test]
fn changed_revision_even_identical_bytes_requires_new_approval_before_first_probe() {
    for bytes in ["initial", "different"] {
        let f = Fixture::new();
        let update = format!(
            "  - id: replace\n    uses: process:fixture.documents/call\n    with: {{ops: [{{path: {{$document: file, access: write}}, op: write, content: {bytes}}}]}}\n"
        );
        f.start("", &(GATE.to_string() + &update + CONSUME));
        let reviewed = f.request()["review_documents"][0].clone();
        f.decide(GateDecision::Approved);
        assert_eq!(f.resume(), "failed");
        let state = f.state();
        assert!(
            state["steps"]["consume"]["last_result"]["error"]["message"]
                .as_str()
                .unwrap()
                .contains("not covered"),
            "{state}"
        );
        let head = &read(&f.run_root().join("documents/heads.json"))["file"];
        assert_ne!(head["revision_id"], reviewed["revision_id"]);
        assert_eq!(
            head["blob"]["sha256"] == reviewed["blob"]["sha256"],
            bytes == "initial"
        );
        // Exactly replace's deferred probe and action ran. Consumer never probes.
        assert_eq!(
            fs::read_to_string(f.workspace.join("startups"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }
}

#[test]
fn restart_waiting_preserves_the_original_immutable_request() {
    let f = Fixture::new();
    f.start("", &(GATE.to_string() + CONSUME));
    let request = f.request();
    // Latest is a non-authoritative projection; neither restart nor review reads it.
    write(
        &f.run_root().join("documents/heads.json"),
        &json!({"file": {"revision_id": "untrusted-new-head"}}),
    );
    let restarted = TransistContext::with_home(&f.workspace, &f.home);
    assert_eq!(restarted.run_started_run("run").unwrap().status, "blocked");
    assert_eq!(f.request(), request);
    assert_eq!(f.state()["steps"]["review"]["executions"], 2);
    f.decide(GateDecision::Approved);
    assert_eq!(f.resume(), "success");
    assert_eq!(read(&f.history())["review_request"], request);
}

#[test]
fn waiting_request_does_not_follow_a_new_committed_head_and_old_content_stays_inspectable() {
    exercise_new_head(false);
}

#[test]
fn gate_authorization_request_rejects_stale_revision_even_with_identical_bytes() {
    exercise_new_head(true);
}

fn exercise_new_head(verified: bool) {
    use transist::InspectionQueryPort;
    use transist_core::ports::{
        DocumentOutput, DocumentStorePort, RunStorePort, RunStoreStepExecution,
    };
    let f = if verified {
        Fixture::governed()
    } else {
        Fixture::new()
    };
    let writer = "  - id: replace\n    uses: process:fixture.documents/call\n    with: {ops: [{path: {$document: file, access: write}, op: write, content: later}]}\n";
    let gate = if verified {
        verified_gate()
    } else {
        GATE.into()
    };
    f.start("", &(gate + writer + CONSUME));
    let authorization = verified.then(|| f.ctx.gate_authorization_request("run", None).unwrap());
    let original = f.request();
    // Controlled successful publication while the root runner is stopped at its gate.
    let store = transist_storage_local::LocalRunStore::new(
        transist_storage_local::LocalStorageConfig::new(&f.home),
    );
    let mut run = store.load_run("run").unwrap().unwrap();
    let step = run.steps.get_mut("replace").unwrap();
    step.executions = 1;
    step.status = transist_core::KernelStepStatus::Running;
    store.update_run_state("run", &run).unwrap();
    let path = f.root.join("publication");
    fs::write(&path, if verified { "initial" } else { "later" }).unwrap();
    let revisions = store
        .prepare_document_revisions(
            "run",
            "replace",
            1,
            &[DocumentOutput {
                document: "file".into(),
                path,
            }],
            &transist_core::Redactor::default(),
        )
        .unwrap();
    let mut result = f.state()["steps"]["review"]["last_result"].clone();
    result["step_id"] = "replace".into();
    result["status"] = "success".into();
    result["output"] = json!({});
    let completion = json!({"run_id":"run","step_id":"replace","execution":1,"status":"success","started_at_ms":1,"finished_at_ms":2,"result":result,"document_revisions":revisions});
    store
        .store_step_execution(&RunStoreStepExecution {
            run_id: "run".into(),
            step_id: "replace".into(),
            execution: 1,
            state: transist::KernelValue::from_json(completion),
        })
        .unwrap();
    let step = run.steps.get_mut("replace").unwrap();
    step.status = transist_core::KernelStepStatus::Succeeded;
    step.last_result = Some(serde_json::from_value(result).unwrap());
    store.update_run_state("run", &run).unwrap();
    store.reconcile_document_heads("run").unwrap();
    assert_eq!(f.resume(), "blocked");
    assert_eq!(f.request(), original);
    if let Some(raw) = authorization {
        assert_eq!(f.state()["steps"]["review"]["last_result"]["output"]["gate_authorization_request_bytes"].as_str().unwrap().as_bytes(), raw);
        assert!(
            f.ctx
                .gate_authorization_request("run", None)
                .unwrap_err()
                .to_string()
                .contains("stale gate review revision")
        );
        return;
    }
    let query = transist::TransistInspectionContext::with_home(&f.workspace, &f.home);
    let old_id = original["review_documents"][0]["revision_id"]
        .as_str()
        .unwrap();
    assert_eq!(
        query
            .read_document_content("run", old_id, None)
            .unwrap()
            .unwrap()
            .bytes,
        b"initial"
    );
    f.decide(GateDecision::Approved);
    assert_eq!(f.resume(), "failed");
    assert!(!f.workspace.join("startups").exists());
}

#[test]
fn unpublished_review_document_is_a_durable_request_failure() {
    let f = Fixture::new();
    f.ctx
        .compile_flow_file(
            &f.flow(
                "",
                &(GATE.replace("[file]", "[missing]")
                    + CONSUME
                        .replace("$document: file", "$document: missing")
                        .as_str()),
            ),
        )
        .unwrap();
    f.ctx
        .prepare_workflow("reviews@0.1.0", Some("run"), BTreeMap::new())
        .unwrap();
    assert_eq!(f.resume(), "failed");
    assert!(
        f.state()["steps"]["review"]["last_result"]["stderr"]
            .as_str()
            .unwrap()
            .contains("unpublished")
    );
    assert!(
        f.run_root()
            .join("step_executions/review/execution_001.json")
            .exists()
    );
    assert!(!f.workspace.join("startups").exists());
}

#[test]
fn active_and_history_tampering_fails_closed_for_run_step_gate_execution_and_revision() {
    for history in [false, true] {
        for field in [
            "run_id",
            "step_id",
            "gate_id",
            "execution",
            "revision_id",
            "digest",
            "missing",
        ] {
            let f = Fixture::new();
            f.start("", &(GATE.to_string() + CONSUME));
            f.decide(GateDecision::Approved);
            let path = if history {
                f.history()
            } else {
                f.run_root().join("gates/operator-review.json")
            };
            let mut decision = read(&path);
            match field {
                "execution" => decision["review_request"]["execution"] = 99.into(),
                "revision_id" => {
                    decision["review_request"]["review_documents"][0]["revision_id"] =
                        "0".repeat(64).into()
                }
                "digest" => {
                    decision["review_request"]["review_documents"][0]["blob"]["sha256"] =
                        "0".repeat(64).into()
                }
                "missing" => {
                    decision.as_object_mut().unwrap().remove("review_request");
                }
                _ => decision[field] = "other".into(),
            }
            write(&path, &decision);
            let outcome = f.ctx.run_started_run("run");
            assert!(
                outcome.is_err() || outcome.unwrap().status != "success",
                "{history} {field}"
            );
            assert!(!f.workspace.join("startups").exists(), "{history} {field}");
        }
    }
}

#[test]
fn tampered_request_projection_cannot_change_runtime_owned_review_content() {
    let f = Fixture::new();
    f.start("", &(GATE.to_string() + CONSUME));
    let displayed = f.review_input();
    let path = f.run_root().join("state.json");
    let mut state = read(&path);
    state["steps"]["review"]["last_result"]["output"]["review_request"]["review_documents"][0]["revision_id"] =
        "f".repeat(64).into();
    write(&path, &state);
    assert!(f.ctx.current_document_review_request("run").is_err());
    assert!(
        f.ctx
            .record_gate_decision_with_input("run", None, GateDecision::Approved, displayed)
            .is_err()
    );
    assert!(!f.workspace.join("startups").exists());
    let outcome = f.ctx.run_started_run("run");
    assert!(outcome.is_err() || outcome.unwrap().status == "failed");
    assert!(!f.workspace.join("startups").exists());
}

#[test]
fn consumed_review_history_is_still_checked_before_the_consumer_first_probe() {
    for field in [
        "run_id",
        "step_id",
        "gate_id",
        "execution",
        "decision",
        "missing",
    ] {
        let f = Fixture::new();
        f.start(
            "",
            &(GATE.to_string() + "  - id: pause\n    control: control.gate.manual\n" + CONSUME),
        );
        f.decide(GateDecision::Approved);
        let history = f.history();
        assert_eq!(f.resume(), "blocked");
        let mut record = read(&history);
        match field {
            "execution" => record["review_request"]["execution"] = 99.into(),
            "decision" => record["decision"] = "rejected".into(),
            "missing" => {
                record.as_object_mut().unwrap().remove("review_request");
            }
            _ => record[field] = "wrong".into(),
        }
        write(&history, &record);
        f.decide(GateDecision::Approved);
        assert_eq!(f.resume(), "failed", "{field}");
        assert!(!f.workspace.join("startups").exists(), "{field}");
    }
}

#[test]
fn loop_reentry_cannot_replay_a_consumed_approval_for_unchanged_content() {
    let f = Fixture::new();
    let loop_step = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}, {ref: consume}]\n      until: 'false'\n      max_iters: 3\n";
    f.start("", &(loop_step.to_string() + GATE + CONSUME));
    f.decide(GateDecision::Approved);
    let old = read(&f.history());
    assert_eq!(f.resume(), "blocked");
    assert_ne!(f.request()["execution"], old["review_request"]["execution"]);
    let gates = transist::TransistInspectionContext::with_home(&f.workspace, &f.home)
        .list_gates("run")
        .unwrap()
        .unwrap();
    assert!(
        gates[0].decision.is_none(),
        "an earlier approval is history, not the new request's decision"
    );
    assert_eq!(gates[0].decision_history.len(), 1);
    let count = fs::read_to_string(f.workspace.join("startups"))
        .unwrap()
        .lines()
        .count();
    write(&f.run_root().join("gates/operator-review.json"), &old);
    let outcome = f.ctx.run_started_run("run");
    assert!(outcome.is_err() || outcome.unwrap().status == "failed");
    assert_eq!(
        fs::read_to_string(f.workspace.join("startups"))
            .unwrap()
            .lines()
            .count(),
        count
    );
}

#[test]
fn request_changes_loop_requires_current_review_before_resetting_the_body() {
    let f = Fixture::new();
    let loop_step = "  - id: repeat\n    control: control.noop\n    loop:\n      body: [{ref: review}, {ref: consume}]\n      until: 'false'\n      max_iters: 3\n";
    f.start("", &(loop_step.to_string() + GATE + CONSUME));
    f.decide(GateDecision::RequestChanges);
    let old = read(&f.history());
    assert_eq!(f.resume(), "blocked");
    assert_ne!(f.request()["execution"], old["review_request"]["execution"]);
    assert!(!f.workspace.join("startups").exists());
    write(&f.run_root().join("gates/operator-review.json"), &old);
    let before = f.state()["steps"]["review"]["executions"].clone();
    assert!(f.ctx.run_started_run("run").is_err());
    assert_eq!(f.state()["steps"]["review"]["executions"], before);
    assert!(!f.workspace.join("startups").exists());
}

#[test]
fn review_names_and_gate_bindings_are_literal_recipe_local_and_checked_early() {
    for steps in [
        GATE.replace("[file]", "[unknown]") + CONSUME,
        GATE.replace("[file]", "[file, file]") + CONSUME,
        GATE.replace("[file]", "file") + CONSUME,
        GATE.replace("[file]", "['{{inputs.name}}']") + CONSUME,
        GATE.to_string() + &CONSUME.replace("reviewed_by: review", "reviewed_by: operator-review"),
        GATE.to_string() + &CONSUME.replace("access: read", "access: update"),
        GATE.to_string() + &CONSUME.replace("reviewed_by: review", "reviewed_by: null"),
        GATE.replace("control.gate.manual", "control.noop") + CONSUME,
    ] {
        let f = Fixture::new();
        assert!(
            f.ctx.compile_flow_file(&f.flow("", &steps)).is_err(),
            "{steps}"
        );
        assert!(!f.workspace.join("startups").exists());
    }
}

#[test]
fn nested_gate_shares_root_documents_but_gate_names_do_not_cross_recipe_scope() {
    let f = Fixture::new();
    fs::write(
        f.root.join("child.yaml"),
        format!("schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n{GATE}{CONSUME}"),
    )
    .unwrap();
    f.start(
        "modules: {child: {path: child.yaml}}\n",
        "  - id: produce\n    uses: process:fixture.documents/call\n    with: {ops: [{path: {$document: file, access: write}, op: write, content: initial}]}\n  - id: child\n    module: child\n",
    );
    let child_id = f.state()["steps"]["child"]["last_result"]["output"]["child_run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let child = read(&f.ctx.run_root(&child_id).unwrap().join("state.json"));
    let request = &child["steps"]["review"]["last_result"]["output"]["review_request"];
    assert_eq!(request["run_id"], child_id);
    assert_eq!(request["review_documents"][0]["run_id"], "run");
    assert_eq!(request["review_documents"][0]["step_id"], "produce");
    use transist::InspectionQueryPort;
    let query = transist::TransistInspectionContext::with_home(&f.workspace, &f.home);
    let revision = request["review_documents"][0]["revision_id"]
        .as_str()
        .unwrap();
    assert_eq!(
        query
            .read_document_content(&child_id, revision, None)
            .unwrap()
            .unwrap()
            .bytes,
        b"initial"
    );
    f.decide(GateDecision::Approved);
    assert_eq!(f.resume(), "success");
    let f = Fixture::new();
    fs::write(
        f.root.join("child.yaml"),
        format!("schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n{CONSUME}"),
    )
    .unwrap();
    assert!(
        f.ctx
            .compile_flow_file(&f.flow(
                "modules: {child: {path: child.yaml}}\n",
                &(GATE.to_string() + "  - id: child\n    module: child\n")
            ))
            .is_err()
    );
}

#[test]
fn review3_reviewed_tree_binding_requires_the_exact_approved_revision() {
    let produce = "  - id: produce\n    uses: process:fixture.documents/call\n    with: {ops: [{path: {$document: tree, access: write}, op: tree, content: member}]}\n";
    let gate = GATE.replace("[file]", "[tree]");
    let consume = CONSUME
        .replace("$document: file", "$document: tree")
        .replace("op: read", "op: tree_read")
        .replace("content: initial", "content: member");
    for outcome in ["approved", "rejected", "changed"] {
        let f = Fixture::new();
        let replace = if outcome == "changed" {
            produce
                .replace("id: produce", "id: replace")
                .replace("content: member", "content: different")
        } else {
            String::new()
        };
        f.start("", &(produce.to_string() + &gate + &replace + &consume));
        let request = f.request();
        assert_eq!(request["review_documents"][0]["kind"], "tree");
        assert_eq!(request["review_documents"][0]["file_count"], 1);
        f.decide(if outcome == "rejected" {
            GateDecision::Rejected
        } else {
            GateDecision::Approved
        });
        assert_eq!(
            f.resume(),
            if outcome == "approved" {
                "success"
            } else {
                "failed"
            }
        );
        let state = f.state();
        if outcome == "approved" {
            assert_eq!(
                state["steps"]["consume"]["last_result"]["output"]["seen"],
                json!(["member"])
            );
        } else if outcome == "changed" {
            assert!(
                state["steps"]["consume"]["last_result"]["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("not covered")
            );
        } else {
            assert_eq!(state["steps"]["consume"]["executions"], 0);
        }
        let startups = fs::read_to_string(f.workspace.join("startups"))
            .unwrap()
            .lines()
            .count();
        assert_eq!(startups, if outcome == "rejected" { 2 } else { 4 });
    }
}

#[test]
fn review3_cleanup_reviewed_file_and_tree_bindings_enforce_approval_before_probes() {
    for name in ["file", "tree"] {
        for changed in [false, true] {
            let f = Fixture::new();
            let (write_op, read_op, content) = if name == "tree" {
                ("tree", "tree_read", "member")
            } else {
                ("write", "read", "initial")
            };
            let writer = format!(
                "  - id: produce\n    uses: process:fixture.documents/call\n    with: {{ops: [{{path: {{$document: {name}, access: write}}, op: {write_op}, content: {content}}}]}}\n"
            );
            let produce = if name == "tree" {
                writer.clone()
            } else {
                String::new()
            };
            let replace = if changed {
                writer
                    .replace("id: produce", "id: replace")
                    .replace(&format!("content: {content}"), "content: changed")
            } else {
                String::new()
            };
            let cleanup = format!(
                "cleanup:\n  - id: consume_cleanup\n    when: [success]\n    uses: process:fixture.documents/call\n    with: {{ops: [{{path: {{$document: {name}, access: read, reviewed_by: review}}, op: {read_op}, content: {content}}}], home_probe: '{}'}}\n",
                f.home.join("config.yaml").display()
            );
            f.start(
                &cleanup,
                &(produce + &GATE.replace("[file]", &format!("[{name}]")) + &replace),
            );
            f.decide(GateDecision::Approved);
            f.resume();
            let state = f.state();
            let consumer = &state["cleanup"]["steps"]["consume_cleanup"];
            assert_eq!(
                consumer["status"],
                if changed { "failed" } else { "succeeded" },
                "{state}"
            );
            if changed {
                assert!(
                    consumer["last_result"]["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("not covered")
                );
            } else {
                assert_eq!(consumer["last_result"]["output"]["seen"], json!([content]));
                assert_eq!(
                    consumer["last_request"]["input"]["ops"][0]["path"],
                    json!({"$document":name, "access":"read", "reviewed_by":"review"})
                );
            }
            let startups = fs::read_to_string(f.workspace.join("startups"))
                .unwrap()
                .lines()
                .count();
            assert_eq!(
                startups,
                if name == "tree" { 4 } else { 2 },
                "{name}, changed={changed}"
            );
        }
    }
}
