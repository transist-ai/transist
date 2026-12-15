// SPDX-License-Identifier: MPL-2.0
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_transist"))
        .current_dir(home.parent().unwrap())
        .arg("--home")
        .arg(home)
        .env_remove("TRANSIST_ACTOR")
        .env("HOME", home.parent().unwrap())
        .env("XDG_CONFIG_HOME", home.parent().unwrap())
        .env("TRANSIST_REASON", "from the test environment")
        .args(args)
        .output()
        .unwrap()
}

fn waiting(home: &Path) {
    transist::init_home_dir_with_mode(home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let repo = home.parent().unwrap();
    let path = repo.join("review.workflow.yaml");
    fs::write(&path, "schema: transist.flow.v1\nid: demo\nversion: 0.1.0\nsteps:\n- id: review\n  control: control.gate.manual\n  with: {gate_id: review}\n").unwrap();
    let ctx = transist::TransistContext::with_home(repo, home);
    ctx.compile_flow_file(&path).unwrap();
    ctx.prepare_workflow("demo@0.1.0", Some("run"), Default::default())
        .unwrap();
    assert_eq!(ctx.run_started_run("run").unwrap().status, "blocked");
}

#[test]
fn approver_selectors_expand_exact_signoffs_and_are_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let root = temp.path().join("workflow.yaml");
    fs::write(&root, "schema: transist.flow.v1\nid: demo\nversion: 0.1.0\nmodules: {child: {path: child.yaml}}\nsteps:\n- id: publish\n  control: control.gate.signoff\n- id: feedback\n  control: control.gate.manual\n- id: child\n  module: child\n").unwrap();
    fs::write(temp.path().join("child.yaml"), "schema: transist.module.v1\nid: child\nversion: 1.0.0\nmodules: {leaf: {path: leaf.yaml}}\nsteps:\n- id: nested\n  control: control.gate.signoff\n  with: {gate_id: nested-review}\n- id: leaf\n  module: leaf\n").unwrap();
    fs::write(temp.path().join("leaf.yaml"), "schema: transist.module.v1\nid: leaf\nversion: 1.0.0\nsteps:\n- id: release\n  control: control.gate.signoff\n").unwrap();
    let context = transist::TransistContext::with_home(temp.path(), &home);
    context.compile_flow_file(&root).unwrap();
    let key = temp.path().join("alice.key");
    let public = temp.path().join("alice.pub");
    transist_admin::generate_key("alice", &key).unwrap();
    transist_admin::export_public_key(&key, &public).unwrap();
    let json = |args: &[&str]| {
        let output = cli(&home, args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    json(&[
        "--format",
        "json",
        "approvers",
        "register",
        "alice",
        "--display",
        "Alice",
        "--public-key",
        public.to_str().unwrap(),
    ]);
    for (gate, gates) in [
        (&["--gate", "publish"][..], 1),
        (&["--all-signoffs"][..], 3),
    ] {
        for (outcome, decisions) in [
            (&["--decision", "approved"][..], 1),
            (&["--all-decisions"][..], 2),
        ] {
            for operation in ["grant", "revoke"] {
                let mut args = vec![
                    "--format",
                    "json",
                    "approvers",
                    operation,
                    "alice",
                    "--workflow",
                    "demo@0.1.0",
                ];
                args.extend_from_slice(gate);
                args.extend_from_slice(outcome);
                let result = json(&args);
                let changed = result["changed_grants"].as_array().unwrap();
                assert_eq!(changed.len(), gates * decisions);
                assert!(
                    changed
                        .iter()
                        .all(|row| row["workflow_version"] == "0.1.0"
                            && row["gate_id"] != "feedback")
                );
                assert_eq!(
                    changed
                        .iter()
                        .filter(|row| row["decision"] == "rejected")
                        .count(),
                    if decisions == 2 { gates } else { 0 }
                );
                assert_eq!(
                    changed
                        .iter()
                        .filter(|row| row["workflow_id"] == "demo-module-child"
                            && row["gate_id"] == "nested-review")
                        .count(),
                    if gates == 3 { decisions } else { 0 }
                );
                assert_eq!(
                    changed
                        .iter()
                        .filter(|row| row["workflow_id"] == "demo-module-child-module-leaf"
                            && row["gate_id"] == "release")
                        .count(),
                    if gates == 3 { decisions } else { 0 }
                );
                assert_eq!(json(&args)["changed_grants"], serde_json::json!([]));
            }
        }
    }
    for selectors in [
        &["--all-signoffs", "--gate", "publish", "--all-decisions"][..],
        &[
            "--all-signoffs",
            "--all-decisions",
            "--decision",
            "approved",
        ][..],
        &["--all-signoffs"][..],
        &["--all-decisions"][..],
        &["--all-signoffs", "--decision", "request_changes"][..],
    ] {
        for operation in ["grant", "revoke"] {
            let args = [
                &["approvers", operation, "alice", "--workflow", "demo@0.1.0"][..],
                selectors,
            ]
            .concat();
            assert!(!cli(&home, &args).status.success(), "accepted {args:?}");
        }
    }
    assert!(
        !cli(
            &home,
            &[
                "approvers",
                "grant",
                "alice",
                "--workflow",
                "demo@0.1.1",
                "--all-signoffs",
                "--all-decisions"
            ]
        )
        .status
        .success()
    );
    assert_eq!(
        json(&["--format", "json", "approvers", "show", "alice"])["grants"],
        serde_json::json!([])
    );

    let next = fs::read_to_string(&root).unwrap().replace("0.1.0", "0.1.1");
    fs::write(&root, next).unwrap();
    context.compile_flow_file(&root).unwrap();
    fs::write(&root, "schema: transist.flow.v1\nid: feedback-only\nversion: 0.1.0\nsteps:\n- id: review\n  control: control.gate.manual\n").unwrap();
    context.compile_flow_file(&root).unwrap();
    let update = |operation, workflow, selectors: &[&str]| {
        json(
            &[
                &["approvers", operation, "alice", "--workflow", workflow][..],
                selectors,
            ]
            .concat(),
        )
    };
    update(
        "grant",
        "demo@0.1.0",
        &["--gate", "publish", "--decision", "approved"],
    );
    let changed = update(
        "grant",
        "demo@0.1.0",
        &["--all-signoffs", "--decision", "approved"],
    );
    assert_eq!(changed["changed_grants"].as_array().unwrap().len(), 2);
    assert!(
        changed["changed_grants"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["workflow_id"] != "demo")
    );
    let changed = update(
        "revoke",
        "demo@0.1.1",
        &["--all-signoffs", "--all-decisions"],
    );
    assert_eq!(changed["changed_grants"], serde_json::json!([]));
    let registry = home.join("policy/approvers.json");
    let before = fs::read(&registry).unwrap();
    for operation in ["grant", "revoke"] {
        let output = cli(
            &home,
            &[
                "approvers",
                operation,
                "alice",
                "--workflow",
                "feedback-only@0.1.0",
                "--all-signoffs",
                "--all-decisions",
            ],
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("has no sign-offs"));
        assert_eq!(fs::read(&registry).unwrap(), before);
    }
}

#[test]
fn document_commands_submit_only_the_inspected_request() {
    for (action, outcome) in [
        ("approve", "approved"),
        ("reject", "rejected"),
        ("request-changes", "request_changes"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone)
            .unwrap();
        let flow = temp.path().join("workflow.yaml");
        fs::write(
            &flow,
            r#"schema: transist.flow.v1
id: demo
version: 0.1.0
documents: {draft: {kind: file, max_bytes: 64, initial: example}}
steps:
- id: repeat
  control: control.noop
  loop:
    body: [{ref: review}]
    until: 'steps.review.out.decision == "approved"'
    max_iters: 3
- id: review
  control: control.gate.manual
  with: {review_documents: [draft]}
"#,
        )
        .unwrap();
        let ctx = transist::TransistContext::with_home(temp.path(), &home);
        ctx.compile_flow_file(&flow).unwrap();
        ctx.prepare_workflow("demo@0.1.0", Some("run"), Default::default())
            .unwrap();
        assert_eq!(ctx.run_started_run("run").unwrap().status, "blocked");
        let result = cli(
            &home,
            &["--format", "json", "runs", "gate", "review-request", "run"],
        );
        let shown: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        let id = shown["review_request_id"].as_str().unwrap();
        let status = cli(&home, &["runs", "status", "run"]);
        assert!(
            String::from_utf8_lossy(&status.stdout).contains(&format!("--review-request-id {id}")),
            "{status:?}"
        );
        let mut args = vec![
            "runs",
            "gate",
            action,
            "run",
            "--review-request-id",
            "run/review/99",
        ];
        if action == "request-changes" {
            args.extend(["--reason", "Revise draft"]);
        }
        let stale = cli(&home, &args);
        assert!(String::from_utf8_lossy(&stale.stderr).contains("stale document review request"));
        args[5] = id;
        let result = cli(&home, &args);
        let history = ctx.run_root("run").unwrap().join("gates/history");
        assert!(history.is_dir(), "{result:?}");
        let path = fs::read_dir(history)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let record: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(record["decision"], outcome);
        assert_eq!(record["review_request"], shown["review_request"]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let state = serde_json::Value::from(ctx.runs_show("run").unwrap());
            if outcome == "request_changes"
                && state["status"] == "blocked"
                && state["steps"]["review"]["executions"].as_u64().unwrap() > 1
            {
                let current = ctx.current_document_review_request("run").unwrap().unwrap();
                assert_ne!(current.id(), id);
                assert_eq!(
                    current.review_documents,
                    serde_json::from_value::<transist::GateReviewRequest>(
                        shown["review_request"].clone()
                    )
                    .unwrap()
                    .review_documents
                );
                break;
            }
            if matches!(state["status"].as_str(), Some("success" | "failed")) {
                assert_ne!(outcome, "request_changes");
                assert_eq!(
                    state["status"],
                    if outcome == "approved" {
                        "success"
                    } else {
                        "failed"
                    }
                );
                assert_eq!(
                    state["steps"]["review"]["last_result"]["output"]["decision"],
                    outcome
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{result:?}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

#[test]
fn gate_split_feedback_cli_rejects_env_only_and_blank_comments_and_export() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    waiting(&home);
    let ctx = transist::TransistContext::with_home(temp.path(), &home);
    let state = ctx.run_root("run").unwrap().join("state.json");
    let before = fs::read(&state).unwrap();
    for flags in [&[][..], &["--reason", "   "][..]] {
        let output = cli(
            &home,
            &[&["runs", "gate", "request-changes", "run"][..], flags].concat(),
        );
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("requires a non-empty comment"),
            "{output:?}"
        );
    }
    let output = cli(
        &home,
        &[
            "--format",
            "json",
            "runs",
            "gate",
            "request",
            "run",
            "review",
            "--output",
            "request.json",
        ],
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(!temp.path().join("request.json").exists());
    assert_eq!(fs::read(state).unwrap(), before);
}

#[test]
fn gate_split_feedback_rejects_signed_submission() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    waiting(&home);
    let schema = "transist.signed_gate_decision.v1";
    let payload = json!({
        "schema": schema, "run_id": "run", "gate_id": "review",
        "request_id": "stale-wait", "request_sha256": "0".repeat(64),
        "installation_id": "test-installation", "key_id": "0".repeat(64),
        "decision": "approved", "reason": "test decision", "signed_at_ms": 1,
    });
    let raw = serde_json::to_vec(&json!({
        "schema": schema, "payload": STANDARD.encode(payload.to_string()),
        "signature": STANDARD.encode([0; 64]),
    }))
    .unwrap();
    let ctx = transist::TransistContext::with_home(temp.path(), &home);
    let root = ctx.run_root("run").unwrap();
    let state = fs::read(root.join("state.json")).unwrap();
    let error = ctx.submit_signed_gate_decision(&raw).unwrap_err();
    assert!(format!("{error:#}").contains("feedback gates do not accept signed decisions"));
    assert_eq!(fs::read(root.join("state.json")).unwrap(), state);
    assert!(!root.join("gates/accepted").exists());
}

#[test]
fn gate_split_feedback_cli_approval_omits_actor_and_reason() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    waiting(&home);
    let waiting = cli(
        &home,
        &["--format", "json", "runs", "gate", "review-id", "run"],
    );
    let waiting: serde_json::Value = serde_json::from_slice(&waiting.stdout).unwrap();
    let output = cli(
        &home,
        &[
            "runs",
            "gate",
            "approve",
            "run",
            "--review-id",
            waiting["review_id"].as_str().unwrap(),
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let ctx = transist::TransistContext::with_home(temp.path(), &home);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let state = serde_json::to_value(ctx.runs_show("run").unwrap()).unwrap();
        if state["status"] == "success" {
            break;
        }
        assert!(
            matches!(state["status"].as_str(), Some("blocked" | "running"))
                && std::time::Instant::now() < deadline,
            "standalone gate did not reach success: {state}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let history_dir = ctx.run_root("run").unwrap().join("gates/history");
    let history = fs::read_dir(history_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record: serde_json::Value = serde_json::from_slice(&fs::read(history).unwrap()).unwrap();
    for field in ["actor", "actor_source", "reason"] {
        assert!(record.get(field).is_none(), "{record}");
    }
}
