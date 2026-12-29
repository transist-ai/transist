// SPDX-License-Identifier: MPL-2.0
//! Native APP and MCP execution with an offline test broker.

use super::{destination::Network, execution::execute_fixture};
use crate::{McpAdapter, ProcessAdapter};
use serde_json::json;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use std::{collections::BTreeMap, fs};
use transist_core::ports::{ExecutionInvocation, ManagedBackend, ManagedExecutionResult};
use transist_protocol::{AdapterKind, CanonicalErrorCode};
use transist_storage_local::LocalActiveRecordStore;

const PASSWORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const HOST: &str = "api.example.test";
const FIXTURE_ADAPTERS: [AdapterKind; 2] = [AdapterKind::Process, AdapterKind::Mcp];

mod assurance;

#[cfg(target_os = "macos")]
struct Offline;

#[cfg(target_os = "macos")]
impl Network for Offline {
    async fn resolve(&self, _: hickory_resolver::proto::rr::Name) -> io::Result<Vec<IpAddr>> {
        unreachable!("these fixtures must never resolve an upstream name")
    }

    async fn dial(&self, _: SocketAddr) -> io::Result<tokio::net::TcpStream> {
        unreachable!("these fixtures must never dial an upstream address")
    }
}

#[cfg(target_os = "macos")]
struct FailedDial(Arc<AtomicUsize>);

#[cfg(target_os = "macos")]
impl Network for FailedDial {
    async fn resolve(&self, name: hickory_resolver::proto::rr::Name) -> io::Result<Vec<IpAddr>> {
        assert_eq!(name.to_ascii(), format!("{HOST}."));
        Ok(vec![IpAddr::from([93, 184, 216, 34])])
    }

    async fn dial(&self, address: SocketAddr) -> io::Result<tokio::net::TcpStream> {
        assert_eq!(address, SocketAddr::from(([93, 184, 216, 34], 443)));
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::from(io::ErrorKind::ConnectionRefused))
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    #[cfg(target_os = "macos")]
    run: PathBuf,
    workspace: PathBuf,
    invocation: ExecutionInvocation,
}

impl Fixture {
    fn new(adapter: AdapterKind, mode: &str, direct_port: u16) -> Self {
        let root = tempfile::tempdir().expect("fixture root");
        let base = root.path().canonicalize().expect("canonical fixture root");
        let home = base.join("home");
        let workspace = base.join("workspace");
        let plugin = home.join("plugins/plugin/1.0.0");
        let run = home.join("runs/run-1");
        let artifacts = run.join("artifacts");
        let evidence = run.join("evidence");
        for dir in [&plugin, &workspace, &artifacts, &evidence] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        if matches!(mode, "transport" | "optional") {
            fs::write(workspace.join("hello.bin"), super::hello::fixture(HOST)).unwrap();
        }

        let mut action = json!({
            "name": "run",
            "input_schema": "schema.json",
            "output_schema": "schema.json",
        });
        if adapter == AdapterKind::Mcp {
            action["bindings"] = json!({"tool_name": "run"});
        }
        let manifest = json!({
            "schema": "transist.plugin.v1",
            "id": "plugin",
            "version": "1.0.0",
            "adapter": adapter,
            "package": {"files": ["plugin", "schema.json"]},
            "entrypoint": {
                "type": adapter, "command": "plugin",
                "args": [adapter.as_str(), mode, direct_port.to_string()],
            },
            "actions": [action],
            "capabilities": {
                "supports_cancel": false, "supports_health": false,
                "supports_artifact_hints": false, "supports_evidence_hints": false,
            },
        });
        fs::write(
            plugin.join("plugin.yaml"),
            yaml_serde::to_string(&manifest).expect("fixture manifest"),
        )
        .unwrap();
        fs::write(plugin.join("schema.json"), r#"{"type":"object"}"#).unwrap();
        let executable = plugin.join("plugin");
        let script = if mode == "tls" {
            include_str!("execution_tests/tls.py")
        } else {
            include_str!("execution_tests/child.py")
        };
        #[cfg(target_os = "linux")]
        let script = script.replace("#!/usr/bin/env python3", "#!/usr/bin/python3");
        fs::write(&executable, script).unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();

        let mut policy = json!({
            "workspace_declared": true,
            "filesystem": {"workspace_access": {"mode": "full"}},
            "network": {
                "mode": "managed", "source": "step",
                "allow_hosts": [HOST], "allow_ports": [443], "tls_required": true,
            },
        });
        if adapter == AdapterKind::Mcp {
            // Include ambient proxies in the allowlist so the execution path
            // must remove them after applying the runtime auth environment.
            policy["runtime_auth_context"] = json!({
                "active": true,
                "child_env_allowlist": ["PATH", "HTTPS_PROXY", "https_proxy",
                    "http_proxy", "No_PrOxY", "FIXTURE_PROXY"],
            });
        }
        let request = serde_json::from_value(json!({
            "type": "tep.invoke.request.v1", "protocol_version": "tep.v1",
            "invoke_id": "invoke-1", "run_id": "run-1", "workflow_id": "workflow-1",
            "step": {"id": "step-1", "execution": 1},
            "adapter_kind": adapter, "action": "run", "input": {"value": "fixture-input"},
            "paths": {"run_root": run, "artifacts_dir": artifacts,
                "evidence_dir": evidence, "workspace_dir": workspace},
            "requested_capabilities": [],
            "timeout_ms": match mode { "timeout" => 2_500, "tls" => 60_000, "optional" => 12_000, _ => 8_000 },
            "policy": policy, "metadata": {"plugin_id": "plugin", "plugin_version": "1.0.0"},
        }))
        .expect("fixture request");
        Self {
            _root: root,
            #[cfg(target_os = "macos")]
            run,
            workspace,
            invocation: ExecutionInvocation {
                request,
                secret_values: BTreeMap::new(),
                remote_secret_policy: Default::default(),
            },
        }
    }

    fn execute(&self, network: impl Network) -> ManagedExecutionResult {
        let store = Arc::new(LocalActiveRecordStore);
        match self.invocation.request.adapter_kind {
            AdapterKind::Process => {
                let mut adapter = ProcessAdapter::new(store);
                adapter.termination_grace = Duration::from_secs(1);
                execute_fixture(&adapter, &self.invocation, PASSWORD, network)
            }
            AdapterKind::Mcp => {
                execute_fixture(&McpAdapter::new(store), &self.invocation, PASSWORD, network)
            }
            _ => unreachable!("fixture only supports local adapters"),
        }
        .expect("managed execution result")
    }
}

#[cfg(target_os = "macos")]
mod lifecycle {
    use super::*;
    use crate::{CancelOutcome, cancel_active_invocations_on_disk};
    use transist_core::ports::{ActiveRecordPort, ManagedPairCount};

    impl Fixture {
        fn assert_finished(&self, observation: &ManagedExecutionResult, authority_denials: u64) {
            let kind = self.invocation.request.adapter_kind;
            assert_eq!(
                fs::read_to_string(self.workspace.join("phases")).unwrap_or_default(),
                if kind == AdapterKind::Process {
                    "startup\nhandshake\ninvoke\n"
                } else {
                    "startup\ninitialize\ndiscovery\ninvoke\n"
                },
                "{kind}: {:?}",
                observation.result
            );
            let port: u16 = fs::read_to_string(self.workspace.join("proxy-port"))
                .expect("child saw managed proxy")
                .parse()
                .expect("child recorded the proxy port");
            let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            assert_eq!(
                TcpStream::connect_timeout(&endpoint, Duration::from_secs(1))
                    .expect_err("broker must stop listening before adapter return")
                    .kind(),
                io::ErrorKind::ConnectionRefused
            );
            let pid = fs::read_to_string(self.workspace.join("fixture-pid"))
                .expect("child PID")
                .parse::<u32>()
                .expect("numeric child PID");
            let status = Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .expect("inspect child process");
            assert!(status.status.success() || status.status.code() == Some(1));
            let state = std::str::from_utf8(&status.stdout).unwrap().trim();
            assert!(
                state.is_empty() || state.starts_with('Z'),
                "{kind} child survived adapter return: PID {pid}, state {state}"
            );
            assert!(
                LocalActiveRecordStore
                    .list_records(&self.run)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                !LocalActiveRecordStore
                    .cancel_sentinel_exists(&self.run, &self.invocation.request.invoke_id,)
            );
            let evidence = &observation.evidence;
            assert_eq!(evidence.backend, ManagedBackend::SandboxExec);
            assert!(evidence.complete, "{kind}: {evidence:?}");
            assert_eq!(evidence.denied_by_reason.authority, authority_denials);
            assert_eq!(evidence.denied_by_reason.hello, 0);
            assert_eq!(evidence.denied_by_reason.address, 0);
            assert_eq!(evidence.denied_by_reason.limit, 0);
            assert_eq!(
                evidence.connected_by_pair,
                [ManagedPairCount {
                    host: HOST.into(),
                    port: 443,
                    connections: 0,
                }]
            );
        }

        fn cancel_when_ready(&self) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !self.workspace.join("cancel-ready").is_file() {
                assert!(
                    Instant::now() < deadline,
                    "child never reached the active call"
                );
                thread::sleep(Duration::from_millis(10));
            }
            let outcome = cancel_active_invocations_on_disk(
                &LocalActiveRecordStore,
                &self.run,
                &self.invocation.request.step.id,
                Duration::from_millis(500),
            )
            .expect("external cancellation");
            assert_eq!(outcome.len(), 1, "{outcome:?}");
            assert!(
                matches!(
                    outcome[0].outcome,
                    CancelOutcome::Terminated | CancelOutcome::Killed
                ),
                "{outcome:?}"
            );
        }
    }

    // Other tests change HOME. Set HOME and proxy inputs only in this test process.
    fn isolated(f: impl FnOnce(SocketAddr)) {
        const CHILD: &str = "TRANSIST_MANAGED_EXECUTION_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let operator_home = tempfile::tempdir().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .env("HOME", operator_home.path())
                .env("HTTPS_PROXY", "ambient-uppercase")
                .env("https_proxy", "ambient-lowercase")
                .env("http_proxy", "ambient-http")
                .env("No_PrOxY", "ambient-no-proxy")
                .env("FIXTURE_PROXY", "ambient-custom")
                .output()
                .expect("isolated execution test");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}{stderr}"
            );
            return;
        }

        let direct = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("direct control listener");
        let endpoint = direct.local_addr().unwrap();
        let control = TcpStream::connect_timeout(&endpoint, Duration::from_secs(1)).unwrap();
        direct
            .accept()
            .expect("direct endpoint is reachable from the host");
        drop(control);
        direct.set_nonblocking(true).unwrap();
        f(endpoint);
        assert_eq!(
            direct.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn managed_execution_proxy_is_closed_until_app_invoke_or_mcp_tools_call() {
        isolated(|endpoint| {
            for kind in FIXTURE_ADAPTERS {
                let fixture = Fixture::new(kind, "success", endpoint.port());
                let observation = fixture.execute(Offline);
                assert_eq!(
                    observation.result.status, "success",
                    "{kind}: {:?}",
                    observation.result
                );
                assert_eq!(
                    observation.result.output,
                    json!({"value": "fixture-success"})
                );
                assert!(observation.result.error.is_none());
                assert!(observation.result.stderr.contains("fixture-redaction:"));
                assert!(!observation.result.stderr.contains(PASSWORD));
                assert!(!observation.result.stderr.contains("http://transist:"));
                // The armed broker counted an unauthenticated request, without
                // letting it override the successful plugin result.
                fixture.assert_finished(&observation, 1);
            }
        });
    }

    #[test]
    fn managed_execution_preserves_app_and_mcp_success_after_a_handled_denial() {
        isolated(|endpoint| {
            for kind in FIXTURE_ADAPTERS {
                let fixture = Fixture::new(kind, "denied", endpoint.port());
                let observation = fixture.execute(Offline);
                assert_eq!(observation.result.status, "success");
                assert_eq!(
                    observation.result.output,
                    json!({"value": "fixture-success"})
                );
                assert!(observation.result.error.is_none());
                let details = observation.evidence.diagnostics.as_ref().unwrap();
                assert_eq!(details.not_allowlisted, 1);
                assert_eq!(details.denied_by_pair[0].port, 8443);
                fixture.assert_finished(&observation, 1);
            }
        });
    }

    #[test]
    fn managed_execution_terminal_result_revokes_an_open_tunnel_before_child_exit() {
        isolated(|endpoint| {
            for kind in FIXTURE_ADAPTERS {
                let fixture = Fixture::new(kind, "terminal", endpoint.port());
                let observation = fixture.execute(Offline);
                assert_eq!(
                    observation.result.status, "success",
                    "{kind}: {:?}",
                    observation.result
                );
                assert!(fixture.workspace.join("tunnel-revoked").is_file(), "{kind}");
                fixture.assert_finished(&observation, 0);
            }
        });
    }

    #[test]
    fn managed_execution_preserves_app_and_mcp_success_after_a_failed_dial() {
        isolated(|endpoint| {
            for kind in FIXTURE_ADAPTERS {
                let fixture = Fixture::new(kind, "transport", endpoint.port());
                let dials = Arc::new(AtomicUsize::new(0));
                let observation = fixture.execute(FailedDial(dials.clone()));
                assert_eq!(observation.result.status, "success");
                assert_eq!(dials.load(Ordering::SeqCst), 1);
                assert_eq!(
                    observation.result.output,
                    json!({"value": "fixture-success"})
                );
                assert_eq!(
                    observation
                        .evidence
                        .diagnostics
                        .as_ref()
                        .unwrap()
                        .transport_errors,
                    1
                );
                fixture.assert_finished(&observation, 0);
            }
        });
    }

    #[test]
    fn managed_execution_denial_and_dns_timeout_keep_the_plugin_output() {
        struct StalledDns;
        impl Network for StalledDns {
            async fn resolve(
                &self,
                _: hickory_resolver::proto::rr::Name,
            ) -> io::Result<Vec<IpAddr>> {
                std::future::pending().await
            }

            async fn dial(&self, _: SocketAddr) -> io::Result<tokio::net::TcpStream> {
                unreachable!("no address was resolved")
            }
        }

        isolated(|endpoint| {
            let fixture = Fixture::new(AdapterKind::Process, "optional", endpoint.port());
            let observation = fixture.execute(StalledDns);
            assert_eq!(
                observation.result.status, "success",
                "{:?}",
                observation.result
            );
            assert_eq!(
                observation.result.output,
                json!({"value": "fixture-success"})
            );
            assert!(observation.evidence.complete);
            let details = observation.evidence.diagnostics.unwrap();
            assert_eq!(details.not_allowlisted, 1);
            assert_eq!(
                details.limits[&transist_core::ports::ManagedLimit::DnsTimeout],
                1
            );
        });
    }

    #[test]
    fn managed_execution_broker_crash_still_fails_a_successful_call() {
        isolated(|endpoint| {
            for kind in FIXTURE_ADAPTERS {
                let fixture = Fixture::new(kind, "transport", endpoint.port());
                // This fixture sends a valid ClientHello. Offline panics on DNS,
                // so the worker dies even though the plugin handles the closure.
                let observation = fixture.execute(Offline);
                assert_failure(&observation, CanonicalErrorCode::TransportError);
                assert!(!observation.evidence.complete);
                assert_eq!(observation.result.output, json!({}));
            }
        });
    }

    #[test]
    fn managed_execution_app_and_mcp_revoke_on_protocol_failure_crash_and_timeout() {
        isolated(|endpoint| {
            for kind in FIXTURE_ADAPTERS {
                for mode in ["malformed", "crash", "timeout"] {
                    let fixture = Fixture::new(kind, mode, endpoint.port());
                    let observation = fixture.execute(Offline);
                    let expected = match (mode, kind) {
                        ("malformed", _) | ("crash", AdapterKind::Mcp) => {
                            CanonicalErrorCode::ProtocolError
                        }
                        ("crash", AdapterKind::Process) | ("timeout", _) => {
                            CanonicalErrorCode::TimeoutError
                        }
                        _ => unreachable!(),
                    };
                    assert_failure(&observation, expected);
                    fixture.assert_finished(&observation, 1);
                }
            }
        });
    }

    #[test]
    fn managed_execution_external_cancel_revokes_app_and_mcp_brokers() {
        isolated(|endpoint| {
            for kind in FIXTURE_ADAPTERS {
                let fixture = Fixture::new(kind, "cancel", endpoint.port());
                let observation = thread::scope(|scope| {
                    let cancel = scope.spawn(|| fixture.cancel_when_ready());
                    let result = fixture.execute(Offline);
                    cancel.join().unwrap();
                    result
                });
                assert_eq!(
                    observation.result.status, "cancelled",
                    "{kind}: {:?}",
                    observation.result
                );
                assert_eq!(
                    observation.result.error.as_ref().map(|error| error.code),
                    Some(CanonicalErrorCode::Cancelled)
                );
                fixture.assert_finished(&observation, 1);
            }
        });
    }

    fn assert_failure(observation: &ManagedExecutionResult, code: CanonicalErrorCode) {
        assert_eq!(
            observation.result.status, "failed",
            "{:?}",
            observation.result
        );
        assert_eq!(
            observation.result.error.as_ref().map(|error| error.code),
            Some(code),
            "{:?}",
            observation.result
        );
    }
}
