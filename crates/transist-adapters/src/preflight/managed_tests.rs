// SPDX-License-Identifier: MPL-2.0
//! Managed preflight validation and real closed-sandbox probes.

use super::tests::target;
use super::*;
use crate::{McpAdapter, ProcessAdapter};
use serde_json::json;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use transist_core::ports::PreflightPort;
use transist_storage_local::LocalActiveRecordStore;

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    workspace: PathBuf,
    invocation: PreflightInvocation,
}

impl Fixture {
    fn new(adapter: AdapterKind, endpoint: SocketAddr, declares_proxy: bool) -> Self {
        let root = tempfile::tempdir().expect("fixture root");
        let base = root.path().canonicalize().expect("canonical fixture root");
        let home = base.join("home");
        let workspace = base.join("workspace");
        let plugin = home.join("plugins/plugin/1.0.0");
        let run = home.join("runs/run-1");
        fs::create_dir_all(&plugin).unwrap();
        fs::create_dir(&workspace).unwrap();

        let mut fixture = target();
        fixture.manifest.adapter = adapter;
        let args = vec![
            adapter.to_string(),
            endpoint.ip().to_string(),
            endpoint.port().to_string(),
        ];
        let mut env = BTreeMap::new();
        if declares_proxy {
            env.insert("Custom_PrOxY".into(), "fixture-proxy-value".into());
        }
        fixture.manifest.entrypoint = match adapter {
            AdapterKind::Process => PluginEntrypoint::Process {
                command: "plugin".into(),
                args,
                cwd: None,
                env,
            },
            AdapterKind::Mcp => {
                fixture
                    .action
                    .bindings
                    .insert("tool_name".into(), json!("run"));
                PluginEntrypoint::Mcp {
                    command: "plugin".into(),
                    args,
                    cwd: None,
                    env,
                }
            }
            _ => panic!("expected local probe adapter"),
        };
        fixture.manifest.package.files =
            vec!["plugin".into(), "input.json".into(), "output.json".into()];
        fixture.manifest.actions = vec![fixture.action];
        fs::write(plugin.join("input.json"), r#"{"type":"object"}"#).unwrap();
        fs::write(plugin.join("output.json"), r#"{"type":"object"}"#).unwrap();
        fs::write(
            plugin.join("plugin.yaml"),
            yaml_serde::to_string(&fixture.manifest).unwrap(),
        )
        .unwrap();
        let script = plugin.join("plugin");
        fs::write(&script, SCRIPT).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut request = fixture.request;
        request.adapter_kind = adapter;
        request.paths.run_root = run.display().to_string();
        request.paths.artifacts_dir = run.join("artifacts").display().to_string();
        request.paths.evidence_dir = run.join("evidence").display().to_string();
        request.paths.workspace_dir = workspace.display().to_string();
        request.policy = json!({
            "workspace_declared": true,
            "filesystem": {"workspace_access": {"mode": "full"}},
            "network": managed_network(),
        });
        if adapter == AdapterKind::Mcp {
            request.policy["runtime_auth_context"] = json!({
                "active": true,
                "child_env_allowlist": ["HTTPS_PROXY", "http_proxy", "No_PrOxY", "FIXTURE_PROXY"],
            });
        }
        request.metadata["plugin_version"] = "1.0.0".into();
        request.timeout_ms = Some(8_000);
        Self {
            _root: root,
            home,
            workspace,
            invocation: PreflightInvocation {
                request,
                available_secret_refs: vec!["unused-fixture-secret".into()],
                remote_secret_policy: Default::default(),
            },
        }
    }

    fn assert_no_probe(&self) {
        assert!(!self.home.join(".transist-staging").exists());
        assert!(!self.home.join("runs").exists());
        assert!(!self.workspace.join("probe-started").exists());
    }
}

fn managed_network() -> serde_json::Value {
    json!({
        "mode": "managed", "allow_hosts": ["api.example.test"], "allow_ports": [443],
        "tls_required": true,
    })
}

#[test]
fn managed_preflight_groups_only_exact_policy_matches() {
    let mut first = target();
    first.request.policy["network"] = managed_network();
    let mut same = first.clone();
    same.request.step.id = "same-policy".into();
    let mut changed_port = first.clone();
    changed_port.request.step.id = "different-port".into();
    changed_port.request.policy["network"]["allow_ports"] = json!([8443]);
    let mut changed_host = first.clone();
    changed_host.request.step.id = "different-host".into();
    changed_host.request.policy["network"]["allow_hosts"] = json!(["other.example.test"]);

    let mut groups = BTreeMap::new();
    for target in [first, same, changed_port, changed_host] {
        insert_preflight_probe_target(&mut groups, target).unwrap();
    }
    assert_eq!(groups.len(), 3);
    assert!(
        groups
            .values()
            .any(|group| group.step_ids == ["step-1", "same-policy"])
    );
}

#[test]
fn managed_preflight_http_is_denied_before_loading_the_plugin() {
    let mut target = target();
    target.request.adapter_kind = AdapterKind::Http;
    target.request.policy["network"] = managed_network();
    let invocation = PreflightInvocation {
        request: target.request.clone(),
        available_secret_refs: vec![],
        remote_secret_policy: Default::default(),
    };
    let checks = validate_static_preflight_steps(&[invocation]).unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].kind, MANAGED_EGRESS_UNAVAILABLE);
    assert_eq!(checks[0].status, PreflightStatus::Failed);

    let checks = run_http_preflight_probe(&PreflightProbeGroup {
        target,
        step_ids: vec!["step-1".into()],
    })
    .unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].kind, MANAGED_EGRESS_UNAVAILABLE);
    assert_eq!(checks[0].status, PreflightStatus::Failed);
}

#[test]
fn managed_preflight_static_checks_validate_without_starting_a_probe() {
    #[cfg(target_os = "macos")]
    {
        const CHILD: &str = "TRANSIST_MANAGED_STATIC_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = Command::new("/usr/bin/sandbox-exec")
                .args(["-p", "(version 1) (allow default) (deny network*)"])
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert_test_subprocess_passed(output);
            return;
        }
        let error = TcpListener::bind("127.0.0.1:0").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }

    for adapter in [AdapterKind::Process, AdapterKind::Mcp] {
        assert!(
            managed_egress_available(adapter),
            "{adapter} needs its native backend"
        );
        let endpoint = "127.0.0.1:1".parse().unwrap();
        let mut fixture = Fixture::new(adapter, endpoint, false);
        let checks = validate_static_preflight_steps(std::slice::from_ref(&fixture.invocation))
            .expect("static validation report");
        assert!(
            checks
                .iter()
                .all(|check| check.status == PreflightStatus::Passed),
            "{checks:?}"
        );
        assert!(
            checks
                .iter()
                .any(|check| check.kind == "network_egress_boundary"),
            "{checks:?}"
        );
        let checks =
            validate_deferred_preflight_input(&fixture.invocation, &["/value".into()], None)
                .expect("partial validation");
        assert!(
            checks.iter().any(|check| check.kind == "input_schema"
                && check.status == PreflightStatus::DeferredToDispatch),
            "{checks:?}"
        );
        fixture.assert_no_probe();

        fixture.invocation.request.policy["network"]["allow_ports"] = json!([0]);
        let checks = validate_static_preflight_steps(std::slice::from_ref(&fixture.invocation))
            .expect("invalid policy report");
        assert!(
            checks
                .iter()
                .any(|check| check.kind == "managed_egress_invalid"
                    && check.status == PreflightStatus::Failed),
            "{checks:?}"
        );
        fixture.assert_no_probe();

        let fixture = Fixture::new(adapter, endpoint, true);
        let checks = validate_static_preflight_steps(std::slice::from_ref(&fixture.invocation))
            .expect("manifest proxy report");
        assert_eq!(checks.len(), 1, "{checks:?}");
        assert_eq!(checks[0].kind, "managed_egress_invalid");
        assert_eq!(checks[0].status, PreflightStatus::Failed);
        assert!(!checks[0].message.contains("fixture-proxy-value"));
        fixture.assert_no_probe();
    }
}

#[test]
fn managed_preflight_real_app_and_mcp_probes_keep_network_closed() {
    // Isolate the fixture environment from tests that mutate process-wide variables.
    const CHILD: &str = "TRANSIST_MANAGED_PREFLIGHT_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let operator_home = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HOME", operator_home.path())
            .env("HTTPS_PROXY", "fixture-https-proxy")
            .env("http_proxy", "fixture-http-proxy")
            .env("No_PrOxY", "fixture-no-proxy")
            .env("FIXTURE_PROXY", "fixture-custom-proxy")
            .output()
            .unwrap();
        assert_test_subprocess_passed(output);
        return;
    }

    let host_ip = if cfg!(target_os = "linux") {
        // The private listener binds 127.0.0.1, so a matching port cannot
        // accidentally make this host address reachable in the namespace.
        "127.0.0.2"
    } else {
        "127.0.0.1"
    };
    let listener = TcpListener::bind((host_ip, 0)).unwrap();
    let endpoint = listener.local_addr().unwrap();
    let _control = TcpStream::connect_timeout(&endpoint, Duration::from_secs(2)).unwrap();
    listener
        .accept()
        .expect("the host listener is reachable outside the sandbox");
    listener.set_nonblocking(true).unwrap();

    let process = ProcessAdapter::new(Arc::new(LocalActiveRecordStore));
    let mcp = McpAdapter::new(Arc::new(LocalActiveRecordStore));
    let adapters: [(AdapterKind, &dyn PreflightPort); 2] =
        [(AdapterKind::Process, &process), (AdapterKind::Mcp, &mcp)];
    for (kind, adapter) in adapters {
        assert!(
            managed_egress_available(kind),
            "{kind} needs its native backend"
        );
        let fixture = Fixture::new(kind, endpoint, false);
        let checks = adapter
            .preflight_steps(std::slice::from_ref(&fixture.invocation))
            .unwrap();
        assert!(
            checks
                .iter()
                .all(|check| check.status == PreflightStatus::Passed),
            "{checks:?}"
        );
        assert!(
            checks.iter().any(|check| check.kind == "adapter_handshake"),
            "{checks:?}"
        );
        assert!(fixture.workspace.join("probe-started").exists());
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }
}

fn assert_test_subprocess_passed(output: std::process::Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}{stderr}");
}

const SCRIPT: &str = r#"#!/usr/bin/env python3
import errno, json, os, signal, socket, sys

signal.alarm(12)
role, host, port = sys.argv[1:]
assert not any(name.lower().endswith('_proxy') for name in os.environ)

def assert_network_closed():
    with socket.socket() as client:
        client.settimeout(1)
        if sys.platform == 'linux':
            client.bind(('127.0.0.3', 0))
        observed = client.connect_ex((host, int(port)))
        expected = (errno.ECONNREFUSED,) if sys.platform == 'linux' else (errno.EPERM, errno.EACCES)
        assert observed in expected, (observed, expected)

def receive():
    return json.loads(sys.stdin.readline())

def emit(frame):
    print(json.dumps(frame), flush=True)

def result(message, body):
    emit({'jsonrpc': '2.0', 'id': message['id'], 'result': body})

with open('probe-started', 'w'):
    pass
message = receive()
assert_network_closed()
if role == 'process':
    assert message['type'] == 'app.handshake.request.v1'
    emit({'type': 'app.handshake.response.v1', 'protocol_version': 'app.v1',
          'plugin': {'id': 'plugin', 'version': '1.0.0'}, 'adapter_kind': 'process',
          'capabilities': {'actions': ['run'], 'supports_cancel': False,
                           'supports_health': False, 'supports_artifact_hints': False,
                           'supports_evidence_hints': False}})
else:
    assert role == 'mcp' and message['method'] == 'initialize'
    result(message, {'protocolVersion': message['params']['protocolVersion'],
                     'capabilities': {'tools': {}}})
    assert receive()['method'] == 'notifications/initialized'
    message = receive()
    assert message['method'] == 'tools/list'
    assert_network_closed()
    result(message, {'tools': [{'name': 'run'}]})
"#;
