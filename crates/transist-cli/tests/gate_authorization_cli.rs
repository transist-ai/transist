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
        .env("TRANSIST_ACTOR", "test-environment-actor")
        .env("TRANSIST_REASON", "from the test environment")
        .args(args)
        .output()
        .unwrap()
}

fn waiting(home: &Path, verified: bool) {
    transist::init_home_dir_with_mode(home, transist::RuntimeOperatingMode::Standalone).unwrap();
    let repo = home.parent().unwrap();
    let path = repo.join("review.workflow.yaml");
    fs::write(&path, format!("schema: transist.flow.v1\nid: demo\nversion: 0.1.0\nsteps:\n- id: review\n  control: control.gate.manual\n  with: {{gate_id: review, verified_authorization: {verified}}}\n")).unwrap();
    let ctx = transist::TransistContext::with_home(repo, home);
    ctx.compile_flow_file(&path).unwrap();
    ctx.prepare_workflow("demo@0.1.0", Some("run"), Default::default())
        .unwrap();
    assert_eq!(ctx.run_started_run("run").unwrap().status, "blocked");
}

#[test]
fn gate_authorization_cli_exports_exact_bytes_and_blocks_legacy_actions() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    waiting(&home, true);
    for (action, flags) in [
        ("approve", &["--actor", "from-flag"][..]),
        ("reject", &[][..]),
        ("request-changes", &[][..]),
    ] {
        let output = cli(
            &home,
            &[&["runs", "gate", action, "run"][..], flags].concat(),
        );
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("transist-admin gate sign"),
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
    assert!(output.status.success(), "{output:?}");
    let raw = fs::read(temp.path().join("request.json")).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["sha256"],
        transist::gate_authorization_request_digest(&raw)
    );
    assert!(
        !cli(&home, &["runs", "gate", "submit", "request.json"])
            .status
            .success()
    );
    let ctx = transist::TransistContext::with_home(temp.path(), &home);
    assert_eq!(ctx.gate_authorization_request("run", None).unwrap(), raw);
}

#[test]
fn gate_authorization_cli_keeps_standalone_unverified_path() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    waiting(&home, false);
    let output = cli(
        &home,
        &[
            "runs",
            "gate",
            "approve",
            "run",
            "--actor",
            "local-reviewer",
            "--reason",
            "reviewed",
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
}
