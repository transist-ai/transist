// SPDX-License-Identifier: MPL-2.0
//! Native managed process lifetime checks with a detached descendant.

use super::{destination::Network, execution::execute_fixture};
use crate::{CancelOutcome, ProcessAdapter, cancel_active_invocations_on_disk};
use serde_json::json;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use transist_core::ports::ExecutionInvocation;
use transist_protocol::CanonicalErrorCode;
use transist_storage_local::LocalActiveRecordStore;

const CHILD_ROOT: &str = "TRANSIST_MANAGED_ORPHAN_TEST_ROOT";
const WAIT: Duration = Duration::from_secs(25);
const HOST: &str = "api.example.test";
const PASSWORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Offline;

impl Network for Offline {
    async fn resolve(&self, _: hickory_resolver::proto::rr::Name) -> io::Result<Vec<IpAddr>> {
        unreachable!("the fixture must not resolve an upstream name")
    }

    async fn dial(&self, _: SocketAddr) -> io::Result<tokio::net::TcpStream> {
        unreachable!("the fixture must not dial an upstream address")
    }
}

fn run_fixture(root: &Path) {
    let workspace = root.join("workspace");
    let home = root.join("home");
    let plugin = home.join("plugins/plugin/1.0.0");
    let run = home.join("runs/run-1");
    let artifacts = run.join("artifacts");
    let evidence = run.join("evidence");
    for dir in [&plugin, &artifacts, &evidence] {
        fs::create_dir_all(dir).expect("fixture directory");
    }
    let manifest = json!({
        "schema": "transist.plugin.v1",
        "id": "plugin",
        "version": "1.0.0",
        "adapter": "process",
        "package": {"files": ["plugin", "schema.json"]},
        "entrypoint": {"type": "process", "command": "plugin"},
        "actions": [{"name": "run", "input_schema": "schema.json", "output_schema": "schema.json"}],
        "capabilities": {
            "supports_cancel": false, "supports_health": false,
            "supports_artifact_hints": false, "supports_evidence_hints": false,
        },
    });
    fs::write(
        plugin.join("plugin.yaml"),
        yaml_serde::to_string(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(plugin.join("schema.json"), r#"{"type":"object"}"#).unwrap();
    let shebang = if cfg!(target_os = "linux") {
        "#!/usr/bin/python3"
    } else {
        "#!/usr/bin/env python3"
    };
    let executable = plugin.join("plugin");
    fs::write(
        &executable,
        format!("{shebang}\n{}", include_str!("orphan_tests/child.py")),
    )
    .unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();

    let request = serde_json::from_value(json!({
        "type": "tep.invoke.request.v1", "protocol_version": "tep.v1",
        "invoke_id": "invoke-1", "run_id": "run-1", "workflow_id": "workflow-1",
        "step": {"id": "step-1", "execution": 1},
        "adapter_kind": "process", "action": "run", "input": {},
        "paths": {"run_root": run, "artifacts_dir": artifacts,
            "evidence_dir": evidence, "workspace_dir": workspace},
        "requested_capabilities": [], "timeout_ms": 60_000,
        "policy": {
            "workspace_declared": true,
            "filesystem": {"workspace_access": {"mode": "full"}},
            "network": {
                "mode": "managed", "source": "step",
                "allow_hosts": [HOST], "allow_ports": [443], "tls_required": true,
            },
        },
        "metadata": {"plugin_id": "plugin", "plugin_version": "1.0.0"},
    }))
    .expect("fixture request");
    let invocation = ExecutionInvocation {
        request,
        secret_values: Default::default(),
        remote_secret_policy: Default::default(),
    };
    let adapter = ProcessAdapter::new(Arc::new(LocalActiveRecordStore));
    let observation = execute_fixture(&adapter, &invocation, PASSWORD, Offline).unwrap();
    // The parent kills this process in the runtime-death case. Any adapter
    // return before an external cancellation is a failure.
    assert_eq!(
        observation.result.error.as_ref().map(|error| error.code),
        Some(CanonicalErrorCode::Cancelled),
        "{:?}",
        observation.result
    );
    assert_eq!(observation.result.status, "cancelled");
    assert!(observation.evidence.complete);
    fs::write(workspace.join("cancelled"), []).unwrap();

    // Keep the runtime alive while the parent verifies cancellation. Otherwise
    // a broker that only closes on runtime exit could pass both cases.
    assert!(
        poll(|| (!workspace.join("fixture-live").exists()).then_some(())).is_some(),
        "controller did not release the runtime"
    );
}

fn poll<T>(mut observe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = observe() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn orphan_exited(lock: &File) -> bool {
    use rustix::fs::{FlockOperation, flock};
    match flock(lock, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => true,
        Err(rustix::io::Errno::WOULDBLOCK) => false,
        Err(error) => panic!("orphan lock: {error}"),
    }
}

struct Runtime {
    child: Child,
    _root: tempfile::TempDir,
    root: PathBuf,
    workspace: PathBuf,
}

impl Runtime {
    fn spawn() -> Self {
        let temporary = tempfile::tempdir().expect("orphan fixture");
        let root = temporary.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let operator_home = root.join("operator-home");
        let scratch = root.join("scratch");
        for dir in [&workspace, &operator_home, &scratch] {
            fs::create_dir(dir).unwrap();
        }
        fs::write(workspace.join("fixture-live"), []).unwrap();
        let log = File::create(root.join("runtime.log")).unwrap();
        let current = thread::current();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", current.name().unwrap(), "--nocapture"])
            .current_dir(&root)
            .env(CHILD_ROOT, &root)
            .env("HOME", &operator_home)
            .env("TMPDIR", &scratch)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        #[cfg(target_os = "linux")]
        crate::filesystem_sandbox::configure_managed_test_launcher(&mut command);
        let child = command.spawn().expect("spawn isolated runtime");
        Self {
            child,
            _root: temporary,
            root,
            workspace,
        }
    }

    fn diagnostics(&self) -> String {
        let runtime = fs::read_to_string(self.root.join("runtime.log")).unwrap_or_default();
        let orphan = fs::read_to_string(self.workspace.join("orphan.log")).unwrap_or_default();
        format!("runtime:\n{runtime}\norphan:\n{orphan}")
    }

    fn wait_for_marker(&mut self, marker: &str) {
        let path = self.workspace.join(marker);
        let result = poll(|| {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(Err(status));
            }
            path.is_file().then_some(Ok(()))
        });
        assert_eq!(
            result,
            Some(Ok(())),
            "waiting for {marker}\n{}",
            self.diagnostics()
        );
    }

    fn wait_for_exit(&mut self) -> ExitStatus {
        poll(|| self.child.try_wait().unwrap())
            .unwrap_or_else(|| panic!("waiting for runtime exit\n{}", self.diagnostics()))
    }

    fn release(&self) {
        let _ = fs::remove_file(self.workspace.join("fixture-live"));
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.release();
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn network_assurance_managed_orphan_cannot_reconnect() {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        run_fixture(Path::new(&root));
        return;
    }

    for runtime_death in [false, true] {
        let mut runtime = Runtime::spawn();
        runtime.wait_for_marker("ready");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(runtime.workspace.join("orphan.lock"))
            .unwrap();
        assert!(
            !orphan_exited(&lock),
            "detached client was not alive before shutdown\n{}",
            runtime.diagnostics()
        );

        if runtime_death {
            runtime.child.kill().expect("SIGKILL the runtime");
            let status = runtime.wait_for_exit();
            assert_eq!(status.signal(), Some(libc::SIGKILL));
        } else {
            let outcomes = cancel_active_invocations_on_disk(
                &LocalActiveRecordStore,
                &runtime.root.join("home/runs/run-1"),
                "step-1",
                Duration::from_secs(2),
            )
            .expect("cancel the active process invocation");
            assert_eq!(outcomes.len(), 1, "{outcomes:?}");
            assert!(
                matches!(
                    outcomes[0].outcome,
                    CancelOutcome::Terminated | CancelOutcome::Killed
                ),
                "{outcomes:?}"
            );
            runtime.wait_for_marker("cancelled");
        }

        if cfg!(target_os = "linux") {
            // The client left the process group. It dies when bubblewrap
            // tears down the PID namespace. Keep the fixture live so the
            // client has no reason to exit on its own.
            assert!(
                poll(|| orphan_exited(&lock).then_some(())).is_some(),
                "detached client survived Linux teardown (runtime_death={runtime_death})\n{}",
                runtime.diagnostics()
            );
        } else {
            // macOS keeps the detached client alive. It must attempt another
            // TCP connect to the same proxy and get ECONNREFUSED.
            fs::write(runtime.workspace.join("retry"), []).unwrap();
            let refused = runtime.workspace.join("refused");
            assert!(
                poll(|| (refused.is_file() && orphan_exited(&lock)).then_some(())).is_some(),
                "detached client did not report connection refusal (runtime_death={runtime_death})\n{}",
                runtime.diagnostics()
            );
        }

        if !runtime_death {
            assert!(
                runtime.child.try_wait().unwrap().is_none(),
                "runtime exited before verification\n{}",
                runtime.diagnostics()
            );
        }
        runtime.release();
        if !runtime_death {
            assert!(
                runtime.wait_for_exit().success(),
                "{}",
                runtime.diagnostics()
            );
        }
    }
}
