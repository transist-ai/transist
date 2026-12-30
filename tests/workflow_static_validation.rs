// SPDX-License-Identifier: MPL-2.0

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use transist::execution_policy::{ExecutionPolicyView, GrantCoverage, ProspectiveStep, StepPhase};
use transist::{
    KernelValue, PreflightMeasurement, RuntimeOperatingMode, TransistContext, ValidationStatus,
    WorkflowReadinessStatus, capture_preflight_measurements, init_home_dir_with_mode,
};
use transist_protocol::{NetworkAccessMode, WorkspaceAccessMode};

fn inspect_policy(
    context: &TransistContext,
    reference: &str,
    trusted: bool,
    local_only: bool,
) -> ExecutionPolicyView {
    let report = context
        .workflow_execution_policy(reference, BTreeMap::new(), trusted, local_only)
        .unwrap();
    let ordinary = context
        .workflow_validation_report(reference, BTreeMap::new(), trusted, local_only)
        .unwrap();
    assert_eq!(
        report.is_validation_passed(),
        ordinary.is_validation_passed()
    );
    let ExecutionPolicyView::Prospective {
        validation_status,
        status,
        run_created,
        checks,
        ..
    } = &report.view
    else {
        panic!("expected prospective policy");
    };
    assert!(!run_created);
    assert_eq!(*validation_status, ordinary.validation_status);
    assert_eq!(
        status,
        serde_json::to_value(ordinary.status)
            .unwrap()
            .as_str()
            .unwrap()
    );
    assert_eq!(
        checks
            .iter()
            .map(|check| (&check.step_path, &check.code, check.status))
            .collect::<Vec<_>>(),
        ordinary
            .checks
            .iter()
            .map(|check| (&check.step_path, &check.code, check.status))
            .collect::<Vec<_>>(),
    );
    report.view
}

fn policy_row<'a>(steps: &'a [ProspectiveStep], path: &str) -> &'a ProspectiveStep {
    steps
        .iter()
        .find(|row| row.step.step_path == path)
        .expect(path)
}

fn home_snapshot(home: &Path) -> BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn collect(dir: &Path, snapshot: &mut BTreeMap<std::path::PathBuf, Option<Vec<u8>>>) {
        for item in fs::read_dir(dir).unwrap() {
            let item = item.unwrap();
            let path = item.path();
            if item.file_type().unwrap().is_dir() {
                collect(&path, snapshot);
                snapshot.insert(path, None);
            } else {
                snapshot.insert(path.clone(), Some(fs::read(path).unwrap()));
            }
        }
    }

    let mut snapshot = BTreeMap::new();
    collect(home, &mut snapshot);
    snapshot
}

fn write_allowlist_config(home: &Path) {
    fs::write(
        home.join("config.yaml"),
        "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n",
    )
    .expect("allowlist config");
}

struct PolicyFixture {
    temp: tempfile::TempDir,
    workspace: std::path::PathBuf,
    home: std::path::PathBuf,
    context: TransistContext,
}

impl PolicyFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let home = temp.path().join("home");
        fs::create_dir(&workspace).unwrap();
        init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).unwrap();
        let context = TransistContext::with_home(&workspace, &home);
        context
            .install_plugin_file(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml"),
            )
            .unwrap();
        Self {
            temp,
            workspace,
            home,
            context,
        }
    }

    fn compile(&self, declarations_and_steps: &str) -> std::path::PathBuf {
        let workflow = self.temp.path().join("policy.yaml");
        fs::write(&workflow, format!(
            "schema: transist.flow.v1\nid: policy.demo\nversion: v1\nworkspace: {{path: {}, access: read_only}}\n{declarations_and_steps}",
            self.workspace.display(),
        )).unwrap();
        self.context.compile_flow_file(&workflow).unwrap();
        workflow
    }

    fn install_adapter(&self, id: &str, adapter: &str, locality: &str) {
        let dir = self.temp.path().join(id);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("schema.json"), r#"{"type":"object"}"#).unwrap();
        fs::write(
            dir.join("probe.sh"),
            format!(
                "#!/bin/sh\ntouch '{}'\nexit 1\n",
                self.temp.path().join("probe-started").display(),
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("probe.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let (entrypoint, bindings) = match adapter {
            "http" => ("type: http, base_url: 'http://127.0.0.1:39101'", ""),
            "mcp" => ("type: mcp, command: probe.sh", "tool_name: echo"),
            _ => panic!("unexpected adapter"),
        };
        fs::write(
            dir.join("plugin.yaml"),
            format!(
                "\
schema: transist.plugin.v1
id: {id}
version: 0.1.0
adapter: {adapter}
{locality}entrypoint: {{{entrypoint}}}
package: {{files: [schema.json, probe.sh]}}
actions:
  - name: echo
    input_schema: schema.json
    output_schema: schema.json
    secret_inputs: []
    bindings: {{{bindings}}}
capabilities:
  supports_cancel: false
  supports_health: false
  supports_artifact_hints: false
  supports_evidence_hints: false
",
            ),
        )
        .unwrap();
        self.context
            .install_plugin_file(&dir.join("plugin.yaml"))
            .unwrap();
    }
}

#[test]
fn execution_policy_http_local_only_and_trust_are_distinct() {
    let fixture = PolicyFixture::new();
    fixture.install_adapter("policy.http", "http", "default_provider_kind: local\n");
    fixture.install_adapter("policy.external", "mcp", "");
    let workflow = fixture.compile(
        "\
plugins: {policy.http: 0.1.0, policy.external: 0.1.0}
steps:
  - id: filtered
    uses: http:policy.http/echo
    network: {mode: allowlist, allow_hosts: [127.0.0.1], allow_ports: [39101]}
  - id: disabled
    uses: http:policy.http/echo
    network: {mode: none}
  - id: external
    uses: mcp:policy.external/echo
",
    );
    let before = home_snapshot(&fixture.home);
    let (view, measurements) = capture_preflight_measurements(|| {
        fixture
            .context
            .workflow_execution_policy("policy.demo@v1", BTreeMap::new(), false, true)
            .unwrap()
            .view
    });
    assert_eq!(
        view,
        inspect_policy(&fixture.context, "policy.demo@v1", false, true)
    );
    assert_eq!(home_snapshot(&fixture.home), before);
    assert!(
        !measurements
            .iter()
            .any(|entry| matches!(entry, PreflightMeasurement::ProbeBatch { .. }))
    );
    let ExecutionPolicyView::Prospective { steps, context, .. } = view else {
        unreachable!()
    };
    assert_eq!(context.runtime_mode.as_deref(), Some("standalone"));
    assert_eq!(context.trusted_execution_mode.as_deref(), Some("disabled"));
    assert_eq!(context.transfer_recording.as_deref(), Some("always"));
    assert_eq!(context.recording_mode.as_deref(), Some("enabled"));
    let filtered = policy_row(&steps, "filtered");
    let network = filtered.current.effective.network.as_ref().unwrap();
    assert_eq!(network.policy.mode, NetworkAccessMode::Loopback);
    assert_eq!(network.policy.allow_hosts, [Some("127.0.0.1".into())]);
    assert_eq!(network.policy.allow_ports, [39101]);
    assert_eq!(network.source.as_deref(), Some("builtin"));
    assert_eq!(
        filtered
            .step
            .resolved
            .network
            .as_ref()
            .unwrap()
            .source
            .as_deref(),
        Some("step")
    );
    assert!(
        filtered
            .current
            .changes
            .contains(&"local_only_ceiling".to_owned())
    );
    assert!(
        filtered
            .current
            .support
            .as_ref()
            .unwrap()
            .limits
            .contains(&"http_host_filtering".to_owned())
    );
    let disabled = policy_row(&steps, "disabled");
    assert_eq!(
        disabled
            .current
            .effective
            .network
            .as_ref()
            .unwrap()
            .policy
            .mode,
        NetworkAccessMode::None
    );
    assert!(
        !disabled
            .current
            .changes
            .contains(&"local_only_ceiling".to_owned())
    );
    let external = policy_row(&steps, "external");
    assert_eq!(external.current.provider_kind.as_deref(), Some("external"));
    assert_eq!(
        external.current.denial_reason.as_deref(),
        Some("local_only_denied_external")
    );

    let trust = fixture.home.join("registry/trust");
    fs::create_dir_all(&trust).unwrap();
    fs::write(
        trust.join("policy.demo-v1.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": "transist.workflow_trust_install.v1",
            "workflow_id": "policy.demo",
            "workflow_version": "v1",
            "workflow_source_path": workflow,
            "signature_source_path": null
        }))
        .unwrap(),
    )
    .unwrap();
    for (mode, profile, forced) in [
        ("standalone", "permissive", true),
        ("governed", "allowlist", false),
    ] {
        fs::write(
            fixture.home.join("config.yaml"),
            format!("version: v1\nruntime: {{mode: {mode}}}\npolicy: {{profile: {profile}}}\n",),
        )
        .unwrap();
        let ExecutionPolicyView::Prospective {
            context,
            checks,
            steps,
            ..
        } = inspect_policy(&fixture.context, "policy.demo@v1", forced, false)
        else {
            unreachable!()
        };
        assert_eq!(context.runtime_mode.as_deref(), Some(mode));
        assert_eq!(context.trusted_execution_mode.as_deref(), Some("enabled"));
        assert_eq!(context.trust_decision.as_deref(), Some("denied"));
        assert!(
            checks.iter().any(|check| check.code == "trusted_execution"
                && check.status == ValidationStatus::Failed)
        );
        assert_eq!(steps.len(), 3);
        assert!(
            steps
                .iter()
                .all(|row| row.current.denial_reason.as_deref()
                    != Some("local_only_denied_external"))
        );
    }
    assert!(!fixture.temp.path().join("probe-started").exists());
}

#[test]
fn execution_policy_workspace_and_exact_grant_coverage() {
    let fixture = PolicyFixture::new();
    let outside = fixture.temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let read = outside.join("read");
    let more = outside.join("more");
    let write = outside.join("write");
    for path in [&read, &more, &write] {
        fs::write(path, "").unwrap();
    }
    let global = format!(
        "read_allow_paths: [{}], write_allow_paths: [{}]",
        read.display(),
        write.display()
    );
    fs::write(
        fixture.home.join("settings.yaml"),
        format!("filesystem_policy: {{{global}}}\n"),
    )
    .unwrap();
    fs::write(fixture.temp.path().join("child.yaml"), format!(
        "\
schema: transist.module.v1
id: child
version: v1
steps:
  - id: echo
    uses: process:shell/echo
    with: {{args: [child]}}
    filesystem_policy: {{workspace_access: {{mode: full}}, read_allow_paths: [{}, {}], write_allow_paths: [{}]}}
",
        read.display(), more.display(), write.display(),
    )).unwrap();
    fixture.compile(&format!(
        "\
plugins: {{shell: 0.1.0}}
filesystem_policy: {{{global}}}
modules: {{child: {{path: child.yaml}}}}
steps:
  - id: root_echo
    uses: process:shell/echo
    with: {{args: [root]}}
    filesystem_policy: {{workspace_access: {{mode: full}}, read_allow_paths: [{}]}}
  - id: child
    module: child
",
        more.display(),
    ));
    let workspace = fixture.workspace.canonicalize().unwrap();
    let workspace_resource = format!("workspace://{}", workspace.display());
    let read_resource = format!("file://{}", read.canonicalize().unwrap().display());
    let write_resource = format!("file://{}", write.canonicalize().unwrap().display());
    for bypassed in [true, false] {
        if !bypassed {
            fs::write(fixture.home.join("config.yaml"), format!(
                "version: v1\nruntime: {{mode: standalone}}\npolicy:\n  profile: allowlist\n  allow:\n    capabilities:\n      - {{capability: filesystem, resource: '{read_resource}', operations: [list, read]}}\n",
            )).unwrap();
        }
        let ExecutionPolicyView::Prospective { steps, .. } =
            inspect_policy(&fixture.context, "policy.demo@v1", false, false)
        else {
            unreachable!()
        };
        for path in ["root_echo", "child/echo"] {
            let row = policy_row(&steps, path);
            assert_eq!(
                row.step
                    .requested
                    .workspace
                    .as_ref()
                    .unwrap()
                    .path
                    .as_deref(),
                workspace.to_str()
            );
            assert_eq!(
                row.step
                    .requested
                    .step
                    .filesystem
                    .as_ref()
                    .unwrap()
                    .workspace_access,
                Some(WorkspaceAccessMode::Full)
            );
            let fs = &row.current.effective.filesystem.as_ref().unwrap().policy;
            assert_eq!(fs.workspace_access, Some(WorkspaceAccessMode::ReadOnly));
            assert_eq!(
                fs.read_allow_paths,
                [read.display().to_string(), more.display().to_string()]
            );
            assert_eq!(fs.write_allow_paths, [write.display().to_string()]);
            assert!(
                row.current
                    .changes
                    .contains(&"workspace_read_only_ceiling".to_owned())
            );
            let grants = &row.current.grants;
            let grant = |resource: &str| {
                grants
                    .iter()
                    .find(|grant| grant.resource.as_deref() == Some(resource))
                    .unwrap()
            };
            assert_eq!(grant(&workspace_resource).operations, ["list", "read"]);
            assert_eq!(grant(&read_resource).operations, ["list", "read"]);
            assert_eq!(
                grant(&write_resource).operations,
                ["create", "delete", "list", "read", "rename", "write"]
            );
            if bypassed {
                assert!(
                    grants
                        .iter()
                        .all(|grant| grant.coverage == GrantCoverage::Bypassed)
                );
            } else {
                assert_eq!(grant(&read_resource).coverage, GrantCoverage::Granted);
                assert_eq!(grant(&workspace_resource).coverage, GrantCoverage::Missing);
                assert_eq!(grant(&write_resource).coverage, GrantCoverage::Missing);
            }
        }
        assert!(
            policy_row(&steps, "root_echo")
                .current
                .changes
                .contains(&"merged_external_paths".to_owned())
        );
    }
}

#[test]
fn execution_policy_managed_grants_deferrals_and_blockers() {
    let fixture = PolicyFixture::new();
    fixture.install_adapter("policy.mcp", "mcp", "");
    fixture.compile(
        "\
plugins: {shell: 0.1.0, policy.mcp: 0.1.0}
steps:
  - id: sibling
    uses: process:shell/echo
    with: {args: [seed]}
  - id: process
    uses: process:shell/exec_with_secret_env
    with: {command: '{{steps.sibling.out.stdout}}', secret_refs: [MY_API_TOKEN]}
    network: {mode: managed, allow_hosts: [b.example.test, a.example.test], allow_ports: [8443, 443], tls_required: true}
  - id: mcp
    uses: mcp:policy.mcp/echo
    network: {mode: managed, allow_hosts: [b.example.test, a.example.test], allow_ports: [8443, 443], tls_required: true}
",
    );
    fs::write(
        fixture.home.join("config.yaml"),
        "\
version: v1
runtime: {mode: standalone}
policy:
  profile: allowlist
  allow:
    plugin_grants:
      - {plugin: 'shell@0.1.0', actions: [exec_with_secret_env]}
      - {plugin: 'policy.mcp@0.1.0', actions: [echo]}
    capabilities:
      - {capability: network, resource: 'https://a.example.test:443', operations: [tunnel]}
      - {capability: network, resource: 'https://b.example.test:8443', operations: [connect]}
",
    )
    .unwrap();
    let ExecutionPolicyView::Prospective { steps, checks, .. } =
        inspect_policy(&fixture.context, "policy.demo@v1", false, false)
    else {
        unreachable!()
    };
    for (path, adapter) in [
        ("process", transist_protocol::AdapterKind::Process),
        ("mcp", transist_protocol::AdapterKind::Mcp),
    ] {
        let row = policy_row(&steps, path);
        let supported = transist_adapters::managed_egress_available(adapter);
        assert_eq!(
            row.current
                .support
                .as_ref()
                .unwrap()
                .managed_egress_available,
            Some(supported)
        );
        let tunnels = row
            .current
            .grants
            .iter()
            .filter(|grant| grant.capability == "network")
            .map(|grant| {
                assert_eq!(grant.operations, ["tunnel"]);
                (grant.resource.as_deref().unwrap(), grant.coverage)
            })
            .collect::<Vec<_>>();
        let expected = [
            "https://a.example.test:443",
            "https://a.example.test:8443",
            "https://b.example.test:443",
            "https://b.example.test:8443",
        ]
        .map(|resource| {
            (
                resource,
                if !supported {
                    GrantCoverage::Unknown
                } else if resource == "https://a.example.test:443" {
                    GrantCoverage::Granted
                } else {
                    GrantCoverage::Missing
                },
            )
        });
        assert_eq!(tunnels, expected);
        let code = if supported {
            "capability_not_granted"
        } else {
            "managed_egress_unavailable"
        };
        assert_eq!(row.current.denial_reason.as_deref(), Some(code));
        assert!(
            checks
                .iter()
                .any(|check| check.step_path.as_deref() == Some(path) && check.code == code)
        );
        if supported && path == "process" {
            for (code, status) in [
                ("secret_value", ValidationStatus::DeferredToPreflight),
                ("deferred_to_dispatch", ValidationStatus::DeferredToDispatch),
            ] {
                assert!(
                    checks
                        .iter()
                        .any(|check| check.step_path.as_deref() == Some(path)
                            && check.code == code
                            && check.status == status),
                    "{checks:#?}"
                );
            }
        }
    }

    for (local_only, code) in [
        (true, "managed_egress_local_only"),
        (false, "managed_egress_policy_required"),
    ] {
        fs::write(
            fixture.home.join("config.yaml"),
            "version: v1\nruntime: {mode: standalone}\npolicy: {profile: permissive}\n",
        )
        .unwrap();
        let ExecutionPolicyView::Prospective { steps, checks, .. } =
            inspect_policy(&fixture.context, "policy.demo@v1", false, local_only)
        else {
            unreachable!()
        };
        assert!(
            policy_row(&steps, "sibling")
                .current
                .effective
                .network
                .is_some()
        );
        for (path, provider) in [("process", "local"), ("mcp", "external")] {
            let row = policy_row(&steps, path);
            assert!(row.current.effective.network.is_none());
            assert_eq!(row.current.provider_kind.as_deref(), Some(provider));
            assert!(
                checks
                    .iter()
                    .any(|check| check.step_path.as_deref() == Some(path) && check.code == code),
                "{checks:#?}"
            );
        }
    }
    assert!(!fixture.temp.path().join("probe-started").exists());

    fs::write(
        fixture.home.join("settings.yaml"),
        "network_policy: {mode: none}\n",
    )
    .unwrap();
    let ExecutionPolicyView::Prospective {
        steps,
        checks,
        status,
        ..
    } = inspect_policy(&fixture.context, "policy.demo@v1", false, false)
    else {
        unreachable!()
    };
    assert_eq!(status, "invalid_definition");
    assert!(steps.is_empty());
    assert!(
        checks
            .iter()
            .any(|check| check.code == "managed_egress_invalid")
    );
}

#[test]
fn execution_policy_input_binding_failure_is_sanitized() {
    let fixture = PolicyFixture::new();
    fixture.compile(
        "\
inputs: {required_input_sentinel: {type: string, required: true}}
steps:
  - id: finish
    control: control.finish
",
    );
    let view = inspect_policy(&fixture.context, "policy.demo@v1", false, false);
    let ExecutionPolicyView::Prospective {
        steps,
        checks,
        status,
        ..
    } = &view
    else {
        unreachable!()
    };
    assert_eq!(status, "invalid_definition");
    assert!(steps.is_empty());
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].code, "bound_validation");
    assert!(
        !serde_json::to_string(&view)
            .unwrap()
            .contains("required_input_sentinel")
    );
}

#[test]
fn execution_policy_keeps_unreachable_network_violations_only() {
    let fixture = PolicyFixture::new();
    fixture.compile(
        "\
plugins: {shell: 0.1.0}
inputs: {enabled: {type: boolean, default: false}}
steps:
  - id: choose
    control: control.noop
    if:
      guard: inputs.enabled == true
      then:
        - ref: blocked
        - ref: ordinary
      else:
        - ref: finish
  - id: blocked
    uses: process:shell/echo
    with: {args: [blocked]}
  - id: ordinary
    uses: process:shell/echo
    with: {args: [ordinary]}
    network: {mode: any}
  - id: finish
    control: control.finish
",
    );
    fs::write(
        fixture.home.join("settings.yaml"),
        "network_policy: {mode: allowlist}\n",
    )
    .unwrap();
    let ExecutionPolicyView::Prospective { steps, .. } =
        inspect_policy(&fixture.context, "policy.demo@v1", false, false)
    else {
        unreachable!()
    };
    assert_eq!(steps.len(), 1);
    let blocked = policy_row(&steps, "blocked");
    assert_eq!(
        blocked.current.denial_reason.as_deref(),
        Some("network_allowlist_unsupported")
    );
    assert!(blocked.current.effective.network.is_none());
}

#[test]
fn managed_validation_reports_nested_step_denials_without_creating_runs() {
    use transist_protocol::AdapterKind;

    const WORKFLOW: &str = "managed.validation@v1";
    const STEP: &str = "nested/consume";
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir(&workspace).unwrap();
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).unwrap();
    write_allowlist_config(&home);
    let context = TransistContext::with_home(&workspace, &home);
    context
        .install_plugin_file(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml"),
        )
        .unwrap();
    fs::write(
        temp.path().join("child.yaml"),
        "\
schema: transist.module.v1
id: child
version: v1
steps:
  - id: consume
    uses: process:shell/echo
    with: {args: [managed]}
    network: {mode: managed, allow_hosts: [api.example.test], allow_ports: [8443], tls_required: true}
",
    )
    .unwrap();
    let workflow = temp.path().join("workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "\
schema: transist.flow.v1
id: managed.validation
version: v1
plugins: {{shell: 0.1.0}}
modules: {{child: {{path: child.yaml}}}}
workspace: {{path: {}, access: read_only}}
steps:
  - id: nested
    module: child
",
            workspace.display()
        ),
    )
    .unwrap();
    context.compile_flow_file(&workflow).unwrap();

    let supported = transist_adapters::managed_egress_available(AdapterKind::Process);
    let standard_denial = if supported {
        "capability_not_granted"
    } else {
        "managed_egress_unavailable"
    };
    for (local_only, code) in [
        (false, standard_denial),
        (true, "managed_egress_local_only"),
    ] {
        let report = context
            .workflow_validation_report(WORKFLOW, BTreeMap::new(), false, local_only)
            .unwrap();
        assert_eq!(report.validation_status, ValidationStatus::Failed);
        assert!(!report.run_created);
        assert!(
            report.checks.iter().any(|check| {
                check.code == code
                    && check.status == ValidationStatus::Failed
                    && check.step_path.as_deref() == Some(STEP)
            }),
            "{report:#?}"
        );
    }

    if supported {
        let validation = context
            .validate_bound_workflow(WORKFLOW, BTreeMap::new(), false, false)
            .unwrap();
        let tunnels: Vec<_> = validation
            .missing_capabilities
            .iter()
            .filter(|request| request.capability.as_str() == "network")
            .collect();
        assert_eq!(tunnels.len(), 1, "{validation:#?}");
        assert_eq!(tunnels[0].resource, "https://api.example.test:8443");
        assert_eq!(tunnels[0].operations, ["tunnel"]);
    }

    fs::write(home.join("settings.yaml"), "network_policy: {mode: none}\n").unwrap();
    let authorization = context
        .authorize_workflow(WORKFLOW, BTreeMap::new(), None, true)
        .unwrap();
    assert_eq!(
        authorization.status,
        transist::WorkflowAuthorizationStatus::Blocked
    );
    assert!(!authorization.run_created);
    assert!(authorization.policy.is_none());
    assert!(authorization.policy_output.is_none());
    assert!(
        authorization.readiness.checks.iter().any(|check| {
            check.status == ValidationStatus::Failed
                && check.message.contains("managed_egress_invalid")
                && check.message.contains(STEP)
        }),
        "{authorization:#?}"
    );
    assert!(!home.join("policy").exists());
    assert!(context.runs_list().unwrap().is_empty());
}

#[test]
fn authored_validation_reports_required_inputs_without_binding_them() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let workflow = temp.path().join("authored.workflow.yaml");
    fs::write(
        &workflow,
        "schema: transist.flow.v1\nid: authored.demo\nversion: v1\ninputs:\n  zebra:\n    type: string\n    required: true\n  alpha:\n    type: string\n    required: true\n  optional:\n    type: string\nsteps:\n  - id: finish\n    control: control.finish\n",
    )
    .expect("workflow");
    let context = TransistContext::with_home(temp.path(), &home);

    let validation = context
        .validate_flow_file(&workflow)
        .expect("authored validation does not bind inputs");

    assert!(validation.is_valid());
    assert_eq!(validation.workflow_ref, "authored.demo@v1");
    assert_eq!(validation.status, ValidationStatus::NotEvaluated);
    assert_eq!(
        validation
            .checks
            .iter()
            .map(|check| (check.code.as_str(), check.status, check.message.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (
                "authored_definition",
                ValidationStatus::Passed,
                "captured workflow definition passed authored validation",
            ),
            (
                "required_input",
                ValidationStatus::NotEvaluated,
                "required workflow input 'alpha' is not evaluated in authored mode",
            ),
            (
                "required_input",
                ValidationStatus::NotEvaluated,
                "required workflow input 'zebra' is not evaluated in authored mode",
            ),
        ]
    );
}

#[test]
fn authored_validation_rejects_a_missing_nested_asset() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let workflow = temp.path().join("workflow.yaml");
    fs::write(
        &workflow,
        "schema: transist.flow.v1\nid: missing.asset\nversion: v1\nmodules:\n  child:\n    path: nested/child.yaml\nsteps:\n  - id: child\n    module: child\n",
    )
    .expect("workflow");

    let error = TransistContext::with_home(temp.path(), &home)
        .validate_flow_file(&workflow)
        .expect_err("missing nested asset must fail authored validation");

    assert!(
        error.to_string().contains("workflow module asset"),
        "{error:#}"
    );
}

#[cfg(unix)]
#[test]
fn authored_validation_rejects_a_symlinked_nested_asset() {
    let temp = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside");
    let home = temp.path().join("home");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let workflow = temp.path().join("workflow.yaml");
    fs::write(
        &workflow,
        "schema: transist.flow.v1\nid: symlinked.asset\nversion: v1\nmodules:\n  child:\n    path: nested/child.yaml\nsteps:\n  - id: child\n    module: child\n",
    )
    .expect("workflow");
    fs::write(
        outside.path().join("child.yaml"),
        "schema: transist.module.v1\nid: child\nversion: v1\nsteps:\n  - id: finish\n    control: control.finish\n",
    )
    .expect("child");
    std::os::unix::fs::symlink(outside.path(), temp.path().join("nested")).expect("nested symlink");

    let error = TransistContext::with_home(temp.path(), &home)
        .validate_flow_file(&workflow)
        .expect_err("symlinked nested asset must fail authored validation");

    assert!(
        error.to_string().contains("workflow module asset"),
        "{error:#}"
    );
}

#[test]
fn bound_workflow_validation_materializes_installed_actions_without_creating_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml");
    context
        .install_plugin_file(&plugin)
        .expect("install shell plugin");

    let workflow = temp.path().join("static.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: static.demo\nversion: v1\nplugins:\n  shell: 0.1.0\nworkspace:\n  path: {}\n  access: full\nsteps:\n  - id: echo\n    uses: process:shell/echo\n    with:\n      args: [static]\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");
    let runs_before = home.join("runs").exists();

    let validation = context
        .validate_bound_workflow("static.demo@v1", BTreeMap::new(), false, false)
        .expect("static validation");

    assert!(validation.is_valid(), "{:#?}", validation.checks);
    assert_eq!(validation.status, ValidationStatus::NotEvaluated);
    assert_eq!(
        validation.workspace_dir,
        fs::canonicalize(&workspace).unwrap()
    );
    assert!(
        validation
            .checks
            .iter()
            .any(|check| check.code == "input_schema")
    );
    assert!(validation.checks.iter().any(|check| {
        check.code == "external_state" && check.status == ValidationStatus::NotEvaluated
    }));
    assert_eq!(home.join("runs").exists(), runs_before);
    assert!(!home.join("runs/run_static-validation").exists());
}

#[test]
fn bound_validation_marks_secret_values_not_evaluated_without_resolving_them() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml");
    context
        .install_plugin_file(&plugin)
        .expect("install shell plugin");
    let workflow = temp.path().join("secret.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: secret.demo\nversion: v1\nplugins:\n  shell: 0.1.0\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: consume\n    uses: process:shell/exec_with_secret_env\n    with:\n      command: env\n      secret_refs: [MY_API_TOKEN]\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("secret.demo@v1", BTreeMap::new(), false, false)
        .expect("validation must not require the secret value");

    assert!(validation.checks.iter().any(|check| {
        check.code == "secret_value"
            && check.status == ValidationStatus::NotEvaluated
            && check.step_path.as_deref() == Some("consume")
    }));
}

#[test]
fn bound_validation_applies_local_only_policy_to_reachable_external_steps() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let plugin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".agents/testing/fixtures/plugins/remote.echo/plugin.yaml");
    context
        .install_plugin_file(&plugin)
        .expect("install remote plugin");
    let workflow = temp.path().join("local-only.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: local.only.demo\nversion: v1\nplugins:\n  remote.echo: 0.1.0\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: remote\n    uses: process:remote.echo/echo\n    with:\n      message: static\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("local.only.demo@v1", BTreeMap::new(), false, true)
        .expect("validation");

    assert!(validation.checks.iter().any(|check| {
        check.code == "local_only_denied_external"
            && check.status == ValidationStatus::Failed
            && check.step_path.as_deref() == Some("remote")
    }));
}

#[test]
fn governed_bound_validation_enables_trust_without_an_explicit_flag() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let workflow = temp.path().join("governed.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: governed.demo\nversion: v1\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: finish\n    control: control.finish\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");
    fs::write(
        home.join("config.yaml"),
        "version: v1\nruntime:\n  mode: governed\npolicy:\n  profile: allowlist\n",
    )
    .expect("governed config");

    let error = context
        .validate_bound_workflow("governed.demo@v1", BTreeMap::new(), false, false)
        .expect_err("governed mode must require trusted execution");

    assert!(
        error
            .to_string()
            .contains("trusted execution requires workflows install --trusted-execution --approve")
    );
}

#[test]
fn bound_validation_marks_mutable_variable_bindings_deferred() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml");
    context
        .install_plugin_file(&plugin)
        .expect("install shell plugin");
    let workflow = temp.path().join("mutable.workflow.yaml");
    fs::write(
        &workflow,
        format!(
                "schema: transist.flow.v1\nid: mutable.demo\nversion: v1\nplugins:\n  shell: 0.1.0\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: produce\n    uses: process:shell/echo\n    with:\n      args: [seed]\n    set:\n      dynamic: '{{{{steps.produce.out.stdout}}}}'\n  - id: consume\n    uses: process:shell/echo\n    with:\n      args: ['{{{{vars.dynamic}}}}']\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("mutable.demo@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert!(validation.checks.iter().any(|check| {
        check.code == "mutable_variable"
            && check.status == ValidationStatus::DeferredToDispatch
            && check.step_path.as_deref() == Some("consume")
    }));
    assert!(validation.checks.iter().any(|check| {
        check.code == "deferred_to_dispatch"
            && check.status == ValidationStatus::DeferredToDispatch
            && check.step_path.as_deref() == Some("consume")
    }));
    assert!(
        validation
            .checks
            .iter()
            .all(|check| check.code != "step_output")
    );
}

#[test]
fn bound_validation_marks_runtime_dependent_prompt_fields_deferred() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    for plugin in [
        Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml"),
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/goose.cli/plugin.yaml"),
    ] {
        context
            .install_plugin_file(&plugin)
            .expect("install plugin");
    }

    for (suffix, prompt_field) in [
        ("inline", "prompt: 'Review {{vars.dynamic}}'"),
        ("file", "prompt_file: prompt.md"),
    ] {
        let workflow_id = format!("dynamic.prompt.{suffix}");
        let workflow = temp.path().join(format!("{suffix}.workflow.yaml"));
        fs::write(temp.path().join("prompt.md"), "Static prompt").expect("prompt file");
        fs::write(
            &workflow,
            format!(
                "schema: transist.flow.v1\nid: {workflow_id}\nversion: v1\nplugins:\n  shell: 0.1.0\n  goose.cli: 0.1.0\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: produce\n    uses: process:shell/echo\n    with:\n      args: [prompt.md]\n    set:\n      dynamic: '{{{{steps.produce.out.stdout}}}}'\n  - id: consume\n    uses: process:goose.cli/run_task\n    {prompt_field}\n",
                workspace.display()
            ),
        )
        .expect("workflow");
        let recipe_path = context
            .compile_flow_file(&workflow)
            .expect("compile workflow");
        if suffix == "file" {
            let mut recipe: transist::Recipe = yaml_serde::from_str(
                &fs::read_to_string(&recipe_path).expect("read compiled recipe"),
            )
            .expect("parse compiled recipe");
            recipe.steps[1]
                .prompt_binding
                .as_mut()
                .expect("prompt binding")
                .source = transist_protocol::RecipePromptSource::File {
                path: "{{vars.dynamic}}".to_string(),
            };
            fs::write(
                &recipe_path,
                yaml_serde::to_string(&recipe).expect("serialize compiled recipe"),
            )
            .expect("write compiled recipe");
        }

        let validation = context
            .validate_bound_workflow(&format!("{workflow_id}@v1"), BTreeMap::new(), false, false)
            .expect("validation");

        assert!(validation.checks.iter().any(|check| {
            check.code == "deferred_to_dispatch"
                && check.status == ValidationStatus::DeferredToDispatch
                && check.step_path.as_deref() == Some("consume")
        }));
        assert!(validation.checks.iter().any(|check| {
            check.code == "input_schema"
                && check.status == ValidationStatus::DeferredToDispatch
                && check.step_path.as_deref() == Some("consume")
        }));
        assert!(validation.checks.iter().all(|check| {
            check.step_path.as_deref() != Some("consume")
                || check.code != "request_preparation"
                || check.status != ValidationStatus::Failed
        }));
    }
}

#[test]
fn bound_validation_preserves_non_blocking_prerequisite_warnings() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let workflow = temp.path().join("warning.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: warning.demo\nversion: v1\nworkspace:\n  path: {}\n  access: read_only\nprerequisites:\n  paths:\n    - path: optional-missing\n      kind: file\n      required: false\nsteps:\n  - id: finish\n    control: control.finish\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("warning.demo@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert_eq!(validation.status, ValidationStatus::Warning);
    assert!(validation.checks.iter().any(|check| {
        check.code == "workflow_prerequisite.path" && check.status == ValidationStatus::Warning
    }));
}

#[test]
fn bound_validation_uses_reachability_for_approval_capabilities() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    write_allowlist_config(&home);
    let context = TransistContext::with_home(&workspace, &home);
    let workflow = temp.path().join("reachable.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: reachable.demo\nversion: v1\nworkspace:\n  path: {}\n  access: read_only\ninputs:\n  require_review:\n    type: boolean\n    required: true\nsteps:\n  - id: choose\n    control: control.noop\n    if:\n      guard: inputs.require_review == true\n      then:\n        - ref: review\n      else:\n        - ref: finish\n  - id: review\n    control: control.gate.manual\n  - id: finish\n    control: control.finish\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow(
            "reachable.demo@v1",
            BTreeMap::from([("require_review".to_string(), KernelValue::Bool(false))]),
            false,
            false,
        )
        .expect("validation");

    assert!(validation.required_capabilities.is_empty());
    assert!(
        validation
            .checks
            .iter()
            .all(|check| check.step_path.as_deref() != Some("review"))
    );
}

#[test]
fn bound_validation_suggests_authority_for_runtime_conditional_subflows_and_gate_decisions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    write_allowlist_config(&home);
    let context = TransistContext::with_home(&workspace, &home);
    context
        .install_plugin_file(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml"),
        )
        .expect("install shell plugin");
    let child = temp.path().join("modules/child.workflow.yaml");
    fs::create_dir_all(child.parent().expect("module parent")).expect("module parent");
    fs::write(
        &child,
        "schema: transist.module.v1\nid: child.demo\nversion: v1\nplugins:\n  shell: 0.1.0\nsteps:\n  - id: nested_action\n    uses: process:shell/exec\n    with:\n      command: printf\n      args: [nested]\n  - id: nested_review\n    control: control.gate.manual\n    with:\n      gate_id: nested-review\n",
    )
    .expect("child workflow");
    let workflow = temp.path().join("root.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: root.demo\nversion: v1\nplugins:\n  shell: 0.1.0\nmodules:\n  nested:\n    path: modules/child.workflow.yaml\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: inspect\n    uses: process:shell/echo\n    with:\n      args: [inspect]\n  - id: choose\n    control: control.noop\n    if:\n      guard: steps.inspect.out.continue == true\n      then:\n        - ref: nested\n  - id: nested\n    module: nested\n  - id: finish\n    control: control.finish\n",
            workspace.display()
        ),
    )
    .expect("root workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("root.demo@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert!(validation.required_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "action" && capability.resource == "shell@0.1.0/exec"
    }));
    assert!(validation.required_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "approval"
            && capability.resource == "root.demo-module-nested/nested-review"
            && capability.operations == ["request"]
    }));
    assert!(validation.required_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "approval"
            && capability.resource == "root.demo-module-nested/nested-review"
            && capability.operations == ["decide"]
    }));
    let suggestion = &validation.policy_suggestion.grant_sets["suggested-root-demo"];
    assert!(
        suggestion
            .plugin_grants
            .iter()
            .any(|grant| { grant.plugin == "shell@0.1.0" && grant.actions.contains("exec") })
    );
    assert!(suggestion.capabilities.iter().any(|capability| {
        capability.capability.as_str() == "approval"
            && capability.resource == "root.demo-module-nested/nested-review"
            && capability.operations == ["decide"]
    }));
}

#[test]
fn bound_validation_recurses_prerequisites_and_approval_with_root_policy_binding() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    write_allowlist_config(&home);
    let context = TransistContext::with_home(&workspace, &home);
    let child = temp.path().join("modules/child.workflow.yaml");
    fs::create_dir_all(child.parent().expect("module parent")).expect("module parent");
    fs::write(
        &child,
        "schema: transist.module.v1\nid: child.demo\nversion: v1\nsteps:\n  - id: review\n    control: control.gate.manual\n    with:\n      gate_id: child-review\n",
    )
    .expect("child");
    let workflow = temp.path().join("root.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: root.demo\nversion: v1\nmodules:\n  nested:\n    path: modules/child.workflow.yaml\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: nested\n    module: nested\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("root.demo@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert_eq!(validation.status, ValidationStatus::Failed);
    assert!(validation.checks.iter().any(|check| {
        check.step_path.as_deref() == Some("nested/review")
            && check.code == "capability_not_granted"
    }));
    assert!(validation.required_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "approval"
            && capability.resource == "root.demo-module-nested/child-review"
    }));
    assert!(validation.required_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "approval" && capability.operations == ["request"]
    }));
    assert!(validation.required_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "approval" && capability.operations == ["decide"]
    }));
    assert_eq!(
        validation.policy_suggestion.workflow_grants[0].workflow,
        "root.demo@v1"
    );
}

#[test]
fn bound_validation_accounts_for_grants_per_step_descriptor() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    fs::write(
        home.join("config.yaml"),
        "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n  allow:\n    capabilities:\n      - capability: plugin\n        resource: shell@0.1.0\n        operations: [load]\n      - capability: action\n        resource: shell@0.1.0/exec\n        operations: [invoke]\n    plugin_grants:\n      - plugin: shell@0.1.0\n        actions: [echo]\n",
    )
    .expect("partial policy");
    fs::write(
        home.join("settings.yaml"),
        "network_policy:\n  mode: none\n",
    )
    .expect("network policy");
    let context = TransistContext::with_home(&workspace, &home);
    context
        .install_plugin_file(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml"),
        )
        .expect("install shell plugin");
    let workflow = temp.path().join("descriptor-grants.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: descriptor.grants\nversion: v1\nplugins:\n  shell: 0.1.0\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: covered\n    uses: process:shell/echo\n    with:\n      args: [covered]\n  - id: uncovered\n    uses: process:shell/exec\n    with:\n      command: printf\n      args: [uncovered]\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("descriptor.grants@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert!(validation.missing_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "adapter" && capability.resource == "process"
    }));
    assert!(validation.missing_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "provider" && capability.resource == "local"
    }));
    assert!(validation.granted_capabilities.iter().any(|capability| {
        capability.capability.as_str() == "adapter" && capability.resource == "process"
    }));
    let suggestion = &validation.policy_suggestion.grant_sets["suggested-descriptor-grants"];
    assert!(suggestion.plugin_grants.is_empty());
    assert!(suggestion.capabilities.iter().any(|capability| {
        capability.capability.as_str() == "adapter" && capability.resource == "process"
    }));
    assert!(suggestion.capabilities.iter().any(|capability| {
        capability.capability.as_str() == "provider" && capability.resource == "local"
    }));

    fs::create_dir(home.join("policy")).expect("policy directory");
    fs::write(
        home.join("policy/suggestion.yaml"),
        yaml_serde::to_string(&validation.policy_suggestion).expect("serialize suggestion"),
    )
    .expect("policy suggestion");
    fs::write(
        home.join("config.yaml"),
        "version: v1\nruntime:\n  mode: standalone\npolicy:\n  profile: allowlist\n  sources: [suggestion.yaml]\n  allow:\n    capabilities:\n      - capability: plugin\n        resource: shell@0.1.0\n        operations: [load]\n      - capability: action\n        resource: shell@0.1.0/exec\n        operations: [invoke]\n    plugin_grants:\n      - plugin: shell@0.1.0\n        actions: [echo]\n",
    )
    .expect("policy with suggestion");

    let promoted_validation = context
        .validate_bound_workflow("descriptor.grants@v1", BTreeMap::new(), false, false)
        .expect("validation after applying suggestion");
    assert!(promoted_validation.is_valid(), "{promoted_validation:#?}");
    assert!(promoted_validation.missing_capabilities.is_empty());
}

#[test]
fn bound_validation_stops_nested_steps_at_blocking_workflow_prerequisites() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let child = temp.path().join("modules/child.workflow.yaml");
    fs::create_dir_all(child.parent().expect("module parent")).expect("module parent");
    fs::write(
        &child,
        "schema: transist.module.v1\nid: child.prereq\nversion: v1\nprerequisites:\n  paths:\n    - path: definitely-missing\n      kind: file\n      required: true\nsteps:\n  - id: review\n    control: control.gate.manual\n",
    )
    .expect("child");
    let workflow = temp.path().join("root.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: root.prereq\nversion: v1\nmodules:\n  nested:\n    path: modules/child.workflow.yaml\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: nested\n    module: nested\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("root.prereq@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert!(validation.checks.iter().any(|check| {
        check.code == "workflow_prerequisite.path"
            && check.status == ValidationStatus::Failed
            && check.step_path.as_deref() == Some("nested")
    }));
    assert!(validation.required_capabilities.is_empty());
}

#[test]
fn bound_validation_uses_root_owned_module_identity() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);
    let child = temp.path().join("modules/child.workflow.yaml");
    fs::create_dir_all(child.parent().expect("module parent")).expect("module parent");
    fs::write(
        &child,
        "schema: transist.module.v1\nid: cycle.demo\nversion: v1\nsteps:\n  - id: finish\n    control: control.finish\n",
    )
    .expect("child");
    let workflow = temp.path().join("root.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "schema: transist.flow.v1\nid: cycle.demo\nversion: v1\nmodules:\n  nested:\n    path: modules/child.workflow.yaml\nworkspace:\n  path: {}\n  access: read_only\nsteps:\n  - id: nested\n    module: nested\n",
            workspace.display()
        ),
    )
    .expect("workflow");
    context
        .compile_flow_file(&workflow)
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("cycle.demo@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert_eq!(validation.status, ValidationStatus::Passed);
    assert!(
        validation
            .checks
            .iter()
            .all(|check| check.code != "subflow_preflight.cycle_detected")
    );
}

#[test]
fn bound_validation_limits_subflow_depth_like_runtime_preflight() {
    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(&workspace).expect("workspace");
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("initialize home");
    let context = TransistContext::with_home(&workspace, &home);

    for depth in (0..=10).rev() {
        let schema = if depth == 0 {
            "transist.flow.v1"
        } else {
            "transist.module.v1"
        };
        let steps = if depth == 10 {
            "steps:\n  - id: finish\n    control: control.finish\n".to_string()
        } else {
            format!(
                "modules:\n  nested-{depth}:\n    path: depth-{}.workflow.yaml\nsteps:\n  - id: nested-{depth}\n    module: nested-{depth}\n",
                depth + 1
            )
        };
        let workspace_binding = if depth == 0 {
            format!(
                "workspace:\n  path: {}\n  access: read_only\n",
                workspace.display()
            )
        } else {
            String::new()
        };
        fs::write(
            temp.path().join(format!("depth-{depth}.workflow.yaml")),
            format!("schema: {schema}\nid: depth.{depth}\nversion: v1\n{workspace_binding}{steps}"),
        )
        .expect("workflow");
    }
    context
        .compile_flow_file(&temp.path().join("depth-0.workflow.yaml"))
        .expect("compile workflow");

    let validation = context
        .validate_bound_workflow("depth.0@v1", BTreeMap::new(), false, false)
        .expect("validation");

    assert!(validation.checks.iter().any(|check| {
        check.code == "subflow_preflight.depth_exceeded"
            && check.status == ValidationStatus::Warning
    }));
}

#[test]
fn execution_policy_drift_blocks_bound_and_live_reports_before_probes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).unwrap();
    let context = TransistContext::with_home(&workspace, &home);
    context
        .install_plugin_file(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/shell/plugin.yaml"),
        )
        .unwrap();

    let plugin_dir = temp.path().join("mcp");
    fs::create_dir(&plugin_dir).unwrap();
    fs::write(plugin_dir.join("schema.json"), r#"{"type":"object"}"#).unwrap();
    fs::write(plugin_dir.join("probe.sh"), "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            plugin_dir.join("probe.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let manifest = plugin_dir.join("plugin.yaml");
    fs::write(
        &manifest,
        "\
schema: transist.plugin.v1
id: network.mcp
version: 0.1.0
adapter: mcp
default_provider_kind: local
entrypoint: {type: mcp, command: probe.sh}
package: {files: [probe.sh, schema.json]}
actions:
  - name: echo
    input_schema: schema.json
    output_schema: schema.json
    secret_inputs: []
    bindings: {tool_name: echo}
capabilities:
  supports_cancel: false
  supports_health: false
  supports_artifact_hints: false
  supports_evidence_hints: false
",
    )
    .unwrap();
    context.install_plugin_file(&manifest).unwrap();
    fs::write(
        temp.path().join("child.yaml"),
        "\
schema: transist.module.v1
id: child
version: v1
steps:
  - id: nested_echo
    uses: mcp:network.mcp/echo
",
    )
    .unwrap();
    let workflow = temp.path().join("network.workflow.yaml");
    fs::write(
        &workflow,
        format!(
            "\
schema: transist.flow.v1
id: network.report
version: v1
plugins: {{shell: 0.1.0, network.mcp: 0.1.0}}
modules: {{child: {{path: child.yaml}}}}
workspace: {{path: {}, access: read_only}}
prerequisites:
  paths:
    - {{path: optional-marker, kind: file, required: false}}
steps:
  - id: sibling
    uses: process:shell/echo
    network: {{mode: any}}
    with: {{args: [seed]}}
    set:
      dynamic: '{{{{steps.sibling.out.stdout}}}}'
  - id: consume
    uses: process:shell/echo
    with: {{args: ['{{{{vars.dynamic}}}}']}}
  - id: nested
    module: child
cleanup:
  - id: clean
    when: [success]
    uses: process:shell/echo
    with: {{args: [clean]}}
",
            workspace.display()
        ),
    )
    .unwrap();
    let marker = workspace.join("optional-marker");
    fs::write(&marker, "").unwrap();
    context
        .install_flow_file_with_trust(&workflow, false)
        .unwrap();

    let workflow_ref = "network.report@v1";
    let before = context
        .workflow_validation_report(workflow_ref, BTreeMap::new(), false, false)
        .unwrap();
    assert!(before.is_validation_passed(), "{before:#?}");
    assert!(before.checks.iter().any(|check| {
        check.step_path.as_deref() == Some("consume")
            && check.status == ValidationStatus::DeferredToDispatch
    }));

    fs::write(
        home.join("settings.yaml"),
        "network_policy: {mode: allowlist}\n",
    )
    .unwrap();
    fs::remove_file(marker).unwrap();
    let code = "network_allowlist_unsupported";
    let expected = ["consume", "nested/nested_echo", "clean"];
    let bound = context
        .validate_bound_workflow(workflow_ref, BTreeMap::new(), false, false)
        .unwrap();
    assert_eq!(bound.status, ValidationStatus::Failed);
    let ExecutionPolicyView::Prospective { steps, .. } =
        inspect_policy(&context, workflow_ref, false, true)
    else {
        unreachable!()
    };
    assert_eq!(steps.len(), 4);
    for path in expected {
        let row = policy_row(&steps, path);
        assert_eq!(row.current.denial_reason.as_deref(), Some(code));
        assert_eq!(
            row.step.resolved.network.as_ref().unwrap().policy.mode,
            NetworkAccessMode::Allowlist
        );
        assert!(row.current.effective.network.is_none());
        assert_eq!(
            row.current
                .support
                .as_ref()
                .unwrap()
                .network_egress_boundary
                .as_deref(),
            Some("not_evaluated")
        );
    }
    assert_eq!(steps.last().unwrap().step.phase, StepPhase::Cleanup);
    let sibling = policy_row(&steps, "sibling");
    assert_eq!(sibling.current.provider_kind.as_deref(), Some("local"));
    assert_eq!(
        sibling
            .current
            .effective
            .network
            .as_ref()
            .unwrap()
            .policy
            .mode,
        NetworkAccessMode::Loopback
    );
    assert_eq!(
        sibling
            .step
            .resolved
            .network
            .as_ref()
            .unwrap()
            .source
            .as_deref(),
        Some("step")
    );
    assert_eq!(sibling.current.changes[0], "local_only_ceiling");
    assert_eq!(
        bound
            .checks
            .iter()
            .filter(|check| check.code == code && check.status == ValidationStatus::Failed)
            .filter_map(|check| check.step_path.as_deref())
            .collect::<Vec<_>>(),
        expected
    );
    for live in [false, true] {
        let ((report, summary, summary_only), measurements) =
            capture_preflight_measurements(|| {
                let inputs = BTreeMap::new();
                let (report, summary) = if live {
                    context.workflow_readiness_report_with_summary(
                        workflow_ref,
                        inputs.clone(),
                        false,
                        false,
                    )
                } else {
                    context.workflow_validation_report_with_summary(
                        workflow_ref,
                        inputs.clone(),
                        false,
                        false,
                    )
                }
                .unwrap();
                let summary_only = if live {
                    context.workflow_readiness_summary(workflow_ref, inputs, false, false)
                } else {
                    context.workflow_validation_summary(workflow_ref, inputs, false, false)
                }
                .unwrap();
                (report, summary, summary_only)
            });
        assert_eq!(report.validation_status, ValidationStatus::Failed);
        assert_eq!(report.status, WorkflowReadinessStatus::NotDeliverable);
        assert!(!report.run_created);
        assert_eq!(summary, summary_only);
        assert_eq!(summary.validation_status, report.validation_status);
        assert_eq!(summary.readiness_status, Some(report.status));
        assert!(!summary.authorization_eligible);

        let blocked: Vec<_> = report
            .checks
            .iter()
            .filter(|check| {
                expected.contains(&check.step_path.as_deref().unwrap_or_default())
                    && check.status == ValidationStatus::Failed
            })
            .map(|check| (check.code.as_str(), check.step_path.as_deref().unwrap()))
            .collect();
        assert_eq!(blocked, expected.map(|path| (code, path)), "{report:#?}");
        let findings: Vec<_> = summary
            .findings
            .iter()
            .filter(|finding| finding.code == code)
            .collect();
        assert_eq!(
            findings
                .iter()
                .map(|finding| finding.occurrences)
                .sum::<usize>(),
            expected.len()
        );
        for path in expected {
            assert!(findings.iter().any(|finding| {
                finding.status == ValidationStatus::Failed
                    && finding
                        .example_step_paths
                        .iter()
                        .any(|example| example == path)
            }));
        }
        assert!(report.checks.iter().any(|check| {
            check.code == "input_schema"
                && check.status == ValidationStatus::Passed
                && check.step_path.as_deref() == Some("sibling")
        }));
        assert!(report.checks.iter().any(|check| {
            check.code == "workflow_prerequisite.path" && check.status == ValidationStatus::Warning
        }));
        assert!(
            !measurements
                .iter()
                .any(|record| matches!(record, PreflightMeasurement::ProbeBatch { .. })),
            "{measurements:?}"
        );
    }
    assert!(context.runs_list().unwrap().is_empty());
}
