// SPDX-License-Identifier: MPL-2.0
mod support;

use serde_json::Value;
use std::process::Output;
use support::TestRepo;

const FLOW: &str = "schema: transist.flow.v1\nid: report.demo\nversion: v1\nsteps:\n  - id: gate\n    control: control.gate.manual\n    with:\n      gate_id: review\n";

fn fixture() -> TestRepo {
    let repo = TestRepo::new();
    let path = repo.write_flow("workflow.yaml", FLOW);
    repo.compile(&path);
    repo
}

fn check(repo: &TestRepo, flags: &[&str]) -> Output {
    repo.cli()
        .current_dir(&repo.repo_root)
        .args(["workflows", "check", "report.demo@v1"])
        .args(flags)
        .output()
        .unwrap()
}

fn home_files(path: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    fn visit(
        root: &std::path::Path,
        path: &std::path::Path,
        files: &mut Vec<(std::path::PathBuf, Vec<u8>)>,
    ) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                visit(root, &path, files);
            } else {
                files.push((
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    std::fs::read(path).unwrap(),
                ));
            }
        }
    }
    let mut files = Vec::new();
    visit(path, path, &mut files);
    files.sort();
    files
}

#[test]
fn execution_policy_defaults_json_failure_and_read_only() {
    let repo = fixture();
    support::write_synthetic_lease(&repo, "orphan", u32::MAX, 60_000);
    let lease = repo.lease_path("orphan");
    let before = std::fs::read(&lease).unwrap();
    let plain = check(&repo, &["--execution-policy"]);
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    assert!(String::from_utf8_lossy(&plain.stdout).contains("## Execution policy"));
    let json = check(&repo, &["--execution-policy", "--format", "json"]);
    assert!(json.status.success());
    let report: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(report["view"], "prospective");
    assert_eq!(report["run_created"], false);
    assert_eq!(std::fs::read(&lease).unwrap(), before);
    let missing = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args([
            "workflows",
            "check",
            "missing@v1",
            "--execution-policy",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&missing.stdout).unwrap()["validation_status"],
        "failed"
    );
    assert!(
        !check(&repo, &["--execution-policy", "--format", "yaml"])
            .status
            .success()
    );
}

fn concise(output: &Output) {
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Workflow: report.demo@v1"), "{text}");
    assert!(
        text.contains("Full report: rerun this command with --format json."),
        "{text}"
    );
    assert!(serde_json::from_slice::<Value>(&output.stdout).is_err());
}

#[test]
fn default_and_plain_captured_stdout_are_concise_in_every_check_mode() {
    let repo = fixture();
    for flags in [&[][..], &["--format", "plain"][..]] {
        concise(&check(&repo, flags));
        for bound in [false, true] {
            let mut cmd = repo.cli();
            cmd.current_dir(&repo.repo_root)
                .args(["workflows", "check", "--path"])
                .arg(repo.repo_root.join("workflow.yaml"))
                .args(flags);
            if bound {
                let inputs = repo.write_flow("inputs.json", "{}");
                cmd.arg("--inputs-file").arg(inputs);
            }
            concise(&cmd.output().unwrap());
        }
    }
}

#[test]
fn explicit_json_preserves_full_diagnostics_in_every_check_mode() {
    let repo = fixture();
    let output = check(&repo, &["--format", "json"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!report["checks"].as_array().unwrap().is_empty());
    assert_eq!(report["checks"], report["validation"]["checks"]);
    assert_eq!(report["schema"], "transist.workflow_readiness.v1");
    for bound in [false, true] {
        let mut cmd = repo.cli();
        cmd.current_dir(&repo.repo_root)
            .args(["workflows", "check", "--format", "json", "--path"])
            .arg(repo.repo_root.join("workflow.yaml"));
        if bound {
            cmd.arg("--inputs-file")
                .arg(repo.write_flow("inputs.json", "{}"));
        }
        let output = cmd.output().unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(report["checks"].is_array());
        assert_eq!(report["mode"], if bound { "bound" } else { "authored" });
    }
}

#[test]
fn evidence_output_is_canonical_and_reusable_with_both_stdout_formats() {
    let repo = fixture();
    for (index, flags) in [vec![], vec!["--format", "json"]].into_iter().enumerate() {
        let path = repo.repo_root.join(format!("readiness-{index}.json"));
        let mut flags = flags;
        flags.extend(["--output", path.to_str().unwrap()]);
        let output = check(&repo, &flags);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let bytes = std::fs::read(&path).unwrap();
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(bytes, serde_json::to_vec(&report).unwrap());
        assert!(report["fingerprint"].is_string());
        if index == 0 {
            concise(&output);
        } else {
            assert_eq!(
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                report
            );
        }
        let prepared = repo
            .cli()
            .current_dir(&repo.repo_root)
            .args([
                "workflows",
                "prepare",
                "report.demo@v1",
                "--run-ref",
                &format!("evidence-{index}"),
                "--readiness-file",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            prepared.status.success(),
            "{}",
            String::from_utf8_lossy(&prepared.stderr)
        );
    }
}

#[test]
fn authorization_summary_and_json_do_not_write_without_noninteractive_approval() {
    let repo = fixture();
    std::fs::create_dir_all(repo.home_dir.join("policy/workflow-authorizations")).unwrap();
    std::fs::write(
        repo.home_dir.join("config.yaml"),
        "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n  sources: [workflow-authorizations]\n",
    )
    .unwrap();
    for format in [None, Some("plain"), Some("json")] {
        let mut cmd = repo.cli();
        cmd.current_dir(&repo.repo_root)
            .args(["workflows", "authorize", "report.demo@v1"]);
        if let Some(format) = format {
            cmd.args(["--format", format]);
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        if format == Some("json") {
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["status"], "planned");
            assert!(report["readiness"]["checks"].is_array());
        } else {
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("Grants to add"),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }
    assert_eq!(
        std::fs::read_dir(repo.home_dir.join("policy/workflow-authorizations"))
            .unwrap()
            .count(),
        0
    );
    assert!(
        transist::TransistContext::with_home(&repo.repo_root, &repo.home_dir)
            .runs_list()
            .unwrap()
            .is_empty()
    );
    let declined = repo
        .cli()
        .current_dir(&repo.repo_root)
        .env(
            "TRANSIST_CLI_TEST_PROMPT",
            r#"{"picker_available":true,"action_confirmations":[false]}"#,
        )
        .args(["workflows", "authorize", "report.demo@v1"])
        .output()
        .unwrap();
    assert!(declined.status.success());
    assert!(String::from_utf8_lossy(&declined.stdout).contains("No grants written"));
    assert_eq!(
        std::fs::read_dir(repo.home_dir.join("policy/workflow-authorizations"))
            .unwrap()
            .count(),
        0
    );
    assert!(
        transist::TransistContext::with_home(&repo.repo_root, &repo.home_dir)
            .runs_list()
            .unwrap()
            .is_empty()
    );
    let output = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args([
            "workflows",
            "authorize",
            "report.demo@v1",
            "--approve",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["status"],
        "applied"
    );
    let already = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args(["workflows", "authorize", "report.demo@v1", "--dry-run"])
        .output()
        .unwrap();
    assert!(already.status.success());
    assert!(String::from_utf8_lossy(&already.stdout).contains("No changes needed"));
}

#[test]
fn blocked_authorization_writes_no_grants_and_creates_no_run() {
    let repo = fixture();
    let output = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args(["workflows", "authorize", "missing@v1", "--approve"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("No grants written"));
    assert!(
        !repo
            .home_dir
            .join("policy/workflow-authorizations")
            .exists()
    );
    assert!(
        transist::TransistContext::with_home(&repo.repo_root, &repo.home_dir)
            .runs_list()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn redirected_check_and_authorization_receipt_stay_concise() {
    let repo = fixture();
    let stdout_path = repo.repo_root.join("stdout.txt");
    let output = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args(["workflows", "check", "report.demo@v1"])
        .stdout(std::fs::File::create(&stdout_path).unwrap())
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = std::fs::read_to_string(&stdout_path).unwrap();
    assert!(text.contains("Workflow: report.demo@v1"));
    assert!(serde_json::from_str::<Value>(&text).is_err());
    std::fs::create_dir_all(repo.home_dir.join("policy/workflow-authorizations")).unwrap();
    std::fs::write(repo.home_dir.join("config.yaml"), "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n  sources: [workflow-authorizations]\n").unwrap();
    let planned = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args(["workflows", "authorize", "report.demo@v1", "--dry-run"])
        .output()
        .unwrap();
    assert!(planned.status.success());
    assert!(String::from_utf8_lossy(&planned.stdout).contains("Grants to add"));
    assert_eq!(
        std::fs::read_dir(repo.home_dir.join("policy/workflow-authorizations"))
            .unwrap()
            .count(),
        0
    );
    let applied = repo
        .cli()
        .current_dir(&repo.repo_root)
        .args(["workflows", "authorize", "report.demo@v1", "--approve"])
        .output()
        .unwrap();
    assert!(applied.status.success());
    let text = String::from_utf8_lossy(&applied.stdout);
    assert!(text.contains("Grants added"));
    assert!(!text.contains("Missing grants:"));
    assert!(serde_json::from_str::<Value>(&text).is_err());
}

#[cfg(unix)]
fn install_network_probe(repo: &TestRepo, context: &transist::TransistContext) {
    use std::{fs, os::unix::fs::PermissionsExt};

    let plugin_dir = repo.repo_root.join("plugin");
    fs::create_dir(&plugin_dir).unwrap();
    fs::write(
        plugin_dir.join("schema.json"),
        r#"{"type":"object","properties":{"message":{"type":"string"}}}"#,
    )
    .unwrap();
    let probe_path = plugin_dir.join("probe.sh");
    fs::write(
        &probe_path,
        r#"#!/bin/sh
set -eu
printf 'started\n' >> "$TRANSIST_WORKSPACE_DIR/probe-started"
IFS= read -r request
printf '%s\n' '{"type":"app.handshake.response.v1","protocol_version":"app.v1","plugin":{"id":"network.probe","version":"0.1.0"},"adapter_kind":"process","capabilities":{"actions":["echo"],"supports_cancel":false,"supports_health":false,"supports_artifact_hints":false,"supports_evidence_hints":false}}'
"#,
    )
    .unwrap();
    fs::set_permissions(probe_path, fs::Permissions::from_mode(0o755)).unwrap();
    let manifest = plugin_dir.join("plugin.yaml");
    fs::write(
        &manifest,
        "\
schema: transist.plugin.v1
id: network.probe
version: 0.1.0
adapter: process
default_provider_kind: local
entrypoint: {type: process, command: probe.sh}
package: {files: [probe.sh, schema.json]}
actions:
  - name: echo
    input_schema: schema.json
    output_schema: schema.json
    secret_inputs: []
    bindings: {}
capabilities:
  supports_cancel: false
  supports_health: false
  supports_artifact_hints: false
  supports_evidence_hints: false
",
    )
    .unwrap();
    context.install_plugin_file(&manifest).unwrap();
}

#[cfg(unix)]
#[test]
fn execution_policy_reports_invoke_and_cleanup_without_probe() {
    let repo = TestRepo::new();
    let workspace = repo.repo_root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let context = transist::TransistContext::with_home(&workspace, &repo.home_dir);
    install_network_probe(&repo, &context);
    let flow = repo.write_flow("policy.yaml", &format!(
        "schema: transist.flow.v1\nid: policy.demo\nversion: v1\nplugins: {{network.probe: 0.1.0}}\nworkspace: {{path: {}, access: full}}\nsteps:\n  - id: main_invoke\n    uses: process:network.probe/echo\ncleanup:\n  - id: cleanup_invoke\n    when: [success]\n    uses: process:network.probe/echo\n",
        workspace.display()
    ));
    context.install_flow_file_with_trust(&flow, false).unwrap();
    let before = home_files(&repo.home_dir);
    let invoke = |format: &str| {
        repo.cli()
            .current_dir(&workspace)
            .args([
                "workflows",
                "check",
                "policy.demo@v1",
                "--execution-policy",
                "--format",
                format,
            ])
            .output()
            .unwrap()
    };
    let json = invoke("json");
    let report: Value = serde_json::from_slice(&json.stdout).unwrap();
    let plain = invoke("plain");
    assert_eq!(json.status.code(), plain.status.code());
    let text = String::from_utf8(plain.stdout).unwrap();
    for step in report["steps"].as_array().unwrap() {
        assert!(text.contains(step["step_path"].as_str().unwrap()));
        assert!(text.contains(step["phase"].as_str().unwrap()));
    }
    assert_eq!(report["steps"].as_array().unwrap().len(), 2);
    assert!(!workspace.join("probe-started").exists());
    assert_eq!(home_files(&repo.home_dir), before);
}

#[cfg(unix)]
#[test]
fn network_policy_drift_blocks_checks_authorization_and_launch_without_probes() {
    use std::fs;

    const WORKFLOW: &str = "network.report@v1";
    const CODE: &str = "network_allowlist_unsupported";
    const BLOCKED: [&str; 3] = ["consume", "nested/nested_echo", "clean"];

    let repo = TestRepo::new();
    let workspace = repo.repo_root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let context = transist::TransistContext::with_home(&workspace, &repo.home_dir);
    install_network_probe(&repo, &context);
    repo.write_flow(
        "child.yaml",
        "\
schema: transist.module.v1
id: child
version: v1
steps:
  - id: nested_echo
    uses: process:network.probe/echo
",
    );
    let workflow_path = repo.write_flow(
        "network.workflow.yaml",
        &format!(
            "\
schema: transist.flow.v1
id: network.report
version: v1
plugins: {{network.probe: 0.1.0}}
modules: {{child: {{path: child.yaml}}}}
workspace: {{path: {}, access: full}}
steps:
  - id: sibling
    uses: process:network.probe/echo
    network: {{mode: any}}
    set:
      dynamic: '{{{{steps.sibling.out.message}}}}'
  - id: consume
    uses: process:network.probe/echo
    with: {{message: '{{{{vars.dynamic}}}}'}}
  - id: nested
    module: child
cleanup:
  - id: clean
    when: [success]
    uses: process:network.probe/echo
",
            workspace.display()
        ),
    );
    context
        .install_flow_file_with_trust(&workflow_path, false)
        .unwrap();
    let command = |subcommand: &str| {
        let mut cmd = repo.cli();
        cmd.current_dir(&workspace)
            .args(["workflows", subcommand, WORKFLOW]);
        cmd
    };
    let failed_json = |output: Output| {
        assert_eq!(
            output.status.code(),
            Some(1),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).expect("JSON failure report")
    };
    let check_paths = |report: &Value| {
        assert_eq!(report["status"], "not_deliverable", "{report}");
        assert_eq!(report["validation_status"], "failed");
        assert_eq!(report["run_created"], false);
        let checks = report["checks"].as_array().unwrap();
        let denials: Vec<_> = checks
            .iter()
            .filter(|check| check["code"] == CODE)
            .collect();
        assert_eq!(denials.len(), BLOCKED.len(), "{report}");
        for (check, path) in denials.iter().zip(BLOCKED) {
            assert_eq!(check["status"], "failed");
            assert_eq!(check["step_path"], path);
        }
        assert!(checks.iter().any(|check| {
            check["step_path"] == "sibling"
                && check["code"] == "input_schema"
                && check["status"] == "passed"
        }));
        assert!(
            !checks
                .iter()
                .any(|check| check["code"] == "adapter_handshake")
        );
    };
    let external_blocker = |report: &Value| {
        let checks = report["checks"].as_array().unwrap();
        let external = &report["diagnostics"]["groups"]["external"];
        assert_eq!(external["failed"], 3);
        let indices = external["check_indices"].as_array().unwrap();
        for (index, check) in checks.iter().enumerate() {
            if check["code"] == CODE {
                assert!(indices.contains(&Value::from(index)));
            }
        }
        let authorization = &report["diagnostics"]["authorization"];
        assert_eq!(authorization["eligible"], false);
        assert!(
            authorization["blocking_codes"]
                .as_array()
                .unwrap()
                .contains(&Value::from(CODE))
        );
    };

    let witness = workspace.join("probe-started");
    let stale_path = repo.repo_root.join("ready-before-drift.json");
    let baseline = command("check")
        .args(["--format", "json", "--output"])
        .arg(&stale_path)
        .output()
        .unwrap();
    assert!(
        baseline.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&baseline.stdout),
        String::from_utf8_lossy(&baseline.stderr)
    );
    let stale_bytes = fs::read(&stale_path).unwrap();
    let baseline: Value = serde_json::from_slice(&stale_bytes).unwrap();
    assert_eq!(baseline["status"], "ready");
    assert_eq!(baseline["run_created"], false);
    assert!(baseline["checks"].as_array().unwrap().iter().any(|check| {
        check["step_path"] == "consume" && check["status"] == "deferred_to_dispatch"
    }));
    assert!(fs::read_to_string(&witness).unwrap().contains("started\n"));
    fs::remove_file(&witness).unwrap();
    fs::write(
        repo.home_dir.join("settings.yaml"),
        "network_policy: {mode: allowlist}\n",
    )
    .unwrap();

    for (flags, mode) in [(&[][..], "validation"), (&["--live"][..], "live_readiness")] {
        for format in [&[][..], &["--format", "plain"][..]] {
            let output = command("check").args(flags).args(format).output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(text.contains("Status: not_deliverable"), "{text}");
            assert!(text.contains(&format!("Evaluation mode: {mode}")), "{text}");
            assert!(text.contains("Validation status: failed"), "{text}");
            assert!(text.contains(CODE), "{text}");
            for path in BLOCKED {
                assert!(text.contains(path), "{text}");
            }
            assert!(
                !text.contains("review exact grants with workflows authorize"),
                "{text}"
            );
            assert!(serde_json::from_slice::<Value>(&output.stdout).is_err());
        }
        let report = failed_json(
            command("check")
                .args(flags)
                .args(["--format", "json"])
                .output()
                .unwrap(),
        );
        assert_eq!(report["evaluation_mode"], mode);
        check_paths(&report);
        external_blocker(&report);
    }

    for full in [false, true] {
        let output_path = repo.repo_root.join(format!("blocked-{full}.json"));
        let mut cmd = command("check");
        cmd.arg("--output").arg(&output_path);
        if full {
            cmd.args(["--format", "json"]);
        }
        let output = cmd.output().unwrap();
        let bytes = fs::read(&output_path).unwrap();
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        if full {
            assert_eq!(failed_json(output), report);
        } else {
            assert_eq!(output.status.code(), Some(1));
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(text.contains("Status: not_deliverable"), "{text}");
            assert!(text.contains(CODE), "{text}");
        }
        assert_eq!(bytes, serde_json::to_vec(&report).unwrap());
        assert!(report["fingerprint"].is_string());
        assert_eq!(report["evaluation_mode"], "live_readiness");
        check_paths(&report);
        external_blocker(&report);
    }

    for (subcommand, run_ref) in [("prepare", "blocked-prepare"), ("run", "blocked-run")] {
        let report = failed_json(
            command(subcommand)
                .args(["--format", "json", "--run-ref", run_ref])
                .output()
                .unwrap(),
        );
        check_paths(&report);
        let stale_rejection = failed_json(
            command(subcommand)
                .args(["--format", "json", "--run-ref", run_ref, "--readiness-file"])
                .arg(&stale_path)
                .output()
                .unwrap(),
        );
        assert_eq!(stale_rejection["status"], "not_deliverable");
        assert_eq!(stale_rejection["run_created"], false);
        assert_eq!(stale_rejection["checks"][0]["code"], "readiness_drift");
        assert_eq!(stale_rejection["checks"][0]["status"], "failed");
    }
    assert_eq!(fs::read(&stale_path).unwrap(), stale_bytes);

    let grants = repo.home_dir.join("policy/workflow-authorizations");
    fs::create_dir_all(&grants).unwrap();
    let config = repo.home_dir.join("config.yaml");
    let policy = "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n  sources: [workflow-authorizations]\n";
    fs::write(&config, policy).unwrap();
    let report = failed_json(
        command("authorize")
            .args(["--approve", "--format", "json"])
            .output()
            .unwrap(),
    );
    assert_eq!(report["status"], "blocked");
    assert_eq!(report["run_created"], false);
    assert!(
        report["diagnostics"]["authorization"]["missing_capabilities"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(report["readiness"]["status"], "not_deliverable");
    assert_eq!(report["readiness"]["validation_status"], "failed");
    assert_eq!(report["readiness"]["run_created"], false);
    external_blocker(&report["readiness"]);
    assert_eq!(
        report["diagnostics"]["authorization"]["blocking_codes"],
        report["readiness"]["diagnostics"]["authorization"]["blocking_codes"]
    );
    let output = command("authorize").arg("--approve").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("No grants written"), "{text}");
    assert!(text.contains(CODE), "{text}");
    assert_eq!(fs::read_to_string(config).unwrap(), policy);
    assert_eq!(fs::read_dir(grants).unwrap().count(), 0);
    assert!(context.runs_list().unwrap().is_empty());
    assert!(!witness.exists(), "a blocked command started a plugin");
}

#[cfg(unix)]
#[test]
fn managed_reports_block_denials_and_plan_only_missing_tunnels_without_spawning() {
    use std::{collections::BTreeMap, fs};

    use serde_json::json;

    const WORKFLOW: &str = "managed.report@v1";
    let repo = TestRepo::new();
    let workspace = repo.repo_root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let context = transist::TransistContext::with_home(&workspace, &repo.home_dir);
    install_network_probe(&repo, &context);
    let workflow_path = repo.write_flow(
        "managed.workflow.yaml",
        &format!(
            "\
schema: transist.flow.v1
id: managed.report
version: v1
plugins: {{network.probe: 0.1.0}}
workspace: {{path: {}, access: full}}
steps:
  - id: consume
    uses: process:network.probe/echo
    with: {{message: managed}}
    network:
      mode: managed
      allow_hosts: [zeta.example.test, alpha.example.test]
      allow_ports: [8443, 443]
      tls_required: true
",
            workspace.display()
        ),
    );
    context.compile_flow_file(&workflow_path).unwrap();

    let grants = repo.home_dir.join("policy/workflow-authorizations");
    fs::create_dir_all(&grants).unwrap();
    let config = repo.home_dir.join("config.yaml");
    let mut policy = format!(
        "\
version: v1
runtime:
  mode: standalone
policy:
  profile: allowlist
  sources: [workflow-authorizations]
  allow:
    plugin_grants: [{{plugin: network.probe@0.1.0, actions: [echo]}}]
    capabilities:
      - {{capability: filesystem, resource: 'workspace://{}', operations: [list, read, create, write, delete, rename]}}
      - {{capability: filesystem, resource: 'run://artifacts', operations: [create, write]}}
      - {{capability: filesystem, resource: 'run://evidence', operations: [create, write]}}
      - {{capability: network, resource: 'https://alpha.example.test:443', operations: [tunnel]}}
      - {{capability: network, resource: 'https://zeta.example.test:443', operations: [connect, redirect]}}
",
        workspace.display()
    );
    fs::write(&config, &policy).unwrap();

    let command = |subcommand: &str, flags: &[&str], exit_code| {
        let output = repo
            .cli()
            .current_dir(&workspace)
            .args(["workflows", subcommand, WORKFLOW, "--format", "json"])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit_code),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["run_created"], false, "{report}");
        report
    };
    let has_denial = |report: &Value, code: &str| {
        report["checks"].as_array().unwrap().iter().any(|check| {
            check["code"] == code && check["status"] == "failed" && check["step_path"] == "consume"
        })
    };
    let assert_blocked_authorization = |report: &Value| {
        assert_eq!(report["status"], "blocked", "{report}");
        assert!(report["policy"].is_null(), "{report}");
        assert!(report["policy_output"].is_null(), "{report}");
        assert_eq!(report["readiness"]["run_created"], false, "{report}");
    };
    let assert_no_effects = || {
        assert_eq!(fs::read_dir(&grants).unwrap().count(), 0);
        assert!(context.runs_list().unwrap().is_empty());
        assert!(
            !workspace.join("probe-started").exists(),
            "validation or authorization started the plugin"
        );
    };

    let local = command("check", &["--local-only", "--live"], 1);
    assert!(has_denial(&local, "managed_egress_local_only"), "{local}");
    assert_eq!(local["diagnostics"]["authorization"]["eligible"], false);
    assert_no_effects();

    let validation = command("check", &[], 1);
    if has_denial(&validation, "managed_egress_unavailable") {
        let live = command("check", &["--live"], 1);
        assert!(has_denial(&live, "managed_egress_unavailable"), "{live}");
        for flag in ["--dry-run", "--approve"] {
            let authorization = command("authorize", &[flag], 1);
            assert_blocked_authorization(&authorization);
            assert!(
                has_denial(&authorization["readiness"], "managed_egress_unavailable"),
                "{authorization}"
            );
        }
    } else {
        assert!(
            has_denial(&validation, "capability_not_granted"),
            "{validation}"
        );
        let dry_run = command("authorize", &["--dry-run"], 0);
        assert_eq!(dry_run["status"], "planned", "{dry_run}");
        assert_eq!(dry_run["readiness"]["run_created"], false);
        let grant_sets = dry_run["policy"]["grant_sets"].as_object().unwrap();
        assert_eq!(grant_sets.len(), 1);
        let grant_set = grant_sets.values().next().unwrap();
        assert!(grant_set["plugin_grants"].is_null(), "{grant_set}");
        let missing_tunnels = json!([
            {"capability": "network", "resource": "https://alpha.example.test:8443", "operations": ["tunnel"]},
            {"capability": "network", "resource": "https://zeta.example.test:443", "operations": ["tunnel"]},
            {"capability": "network", "resource": "https://zeta.example.test:8443", "operations": ["tunnel"]}
        ]);
        assert_eq!(grant_set["capabilities"], missing_tunnels, "{dry_run}");
        assert_eq!(
            dry_run["readiness"]["validation"]["missing_capabilities"],
            missing_tunnels
        );
        assert_no_effects();

        // Change the policy between review and apply.
        let reviewed = context
            .authorize_workflow(WORKFLOW, BTreeMap::new(), None, false)
            .unwrap();
        assert_eq!(reviewed.policy.as_ref(), Some(&dry_run["policy"]));
        policy.push_str(
            "      - {capability: network, resource: 'https://alpha.example.test:8443', operations: [tunnel]}\n",
        );
        fs::write(&config, &policy).unwrap();
        let error = context
            .apply_reviewed_workflow_authorization(BTreeMap::new(), &reviewed)
            .expect_err("adding a grant must invalidate the reviewed set of missing tunnels");
        assert!(
            error.to_string().contains("changed since review"),
            "{error:#}"
        );
        assert_eq!(fs::read_to_string(&config).unwrap(), policy);
        assert_no_effects();

        policy.push_str(
            "      - {capability: network, resource: 'https://zeta.example.test:443', operations: [tunnel]}
      - {capability: network, resource: 'https://zeta.example.test:8443', operations: [tunnel]}
",
        );
        fs::write(&config, &policy).unwrap();
        let validation = command("check", &[], 0);
        assert_eq!(validation["validation_status"], "passed", "{validation}");
        assert!(
            validation["checks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|check| check["code"] != "adapter_handshake")
        );
        let authorization = command("authorize", &["--approve"], 0);
        assert_eq!(
            authorization["status"], "already_authorized",
            "{authorization}"
        );
    }
    assert_no_effects();

    fs::write(
        repo.home_dir.join("settings.yaml"),
        "network_policy: {mode: none}\n",
    )
    .unwrap();
    let authorization = command("authorize", &["--approve"], 1);
    assert_blocked_authorization(&authorization);
    assert!(
        authorization["readiness"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|check| {
                check["status"] == "failed"
                    && check["message"].as_str().is_some_and(|message| {
                        message.contains("managed_egress_invalid") && message.contains("consume")
                    })
            }),
        "{authorization}"
    );
    assert_no_effects();
    assert_eq!(fs::read_to_string(config).unwrap(), policy);
}
