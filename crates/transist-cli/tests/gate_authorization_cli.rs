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
