// SPDX-License-Identifier: MPL-2.0
//! Native Linux launcher and host listener assurance.

use super::{
    Backend, EnvGuard, LAUNCHER_ENV_LOCK, ManagedHandoff, NetworkAccessMode, SandboxPlan,
    build_sandbox_plan_for_backend, bwrap_context, find_sandbox_launcher_for_test,
    make_sandboxed_command, require_bwrap_backend,
};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const PYTHON: &str = "/usr/bin/python3";
const LAUNCHER_ENV: &str = "TRANSIST_SANDBOX_LAUNCHER";
const NAMESPACES: [&str; 3] = ["net", "pid", "user"];
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Pass the matching launcher to an isolated test process.
pub(crate) fn configure_managed_test_launcher(command: &mut Command) {
    let _lock = LAUNCHER_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    command.env(LAUNCHER_ENV, find_sandbox_launcher_for_test());
}

/// Keep launcher selection stable across concurrent positive and negative probes.
pub(crate) fn managed_test_launcher() -> impl Sized {
    let lock = LAUNCHER_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let guard = select_launcher(&find_sandbox_launcher_for_test());
    (guard, lock)
}

fn select_launcher(path: &Path) -> EnvGuard {
    let guard = EnvGuard {
        key: LAUNCHER_ENV,
        old: std::env::var_os(LAUNCHER_ENV),
    };
    // SAFETY: the caller holds the shared launcher test lock.
    unsafe { std::env::set_var(LAUNCHER_ENV, path) };
    guard
}

fn loopback_plan(root: &Path) -> SandboxPlan {
    let (context, filesystem_policy, network_policy) =
        bwrap_context(root, NetworkAccessMode::Loopback);
    build_sandbox_plan_for_backend(
        Some(Backend::Bwrap),
        &filesystem_policy,
        &network_policy,
        &context,
    )
    .expect("loopback bwrap plan")
}

fn spawn_probe(command: &mut Command) -> Child {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn managed probe")
}

fn wait_for_probe(mut child: Child) -> Output {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        if child.try_wait().expect("poll managed probe").is_some() {
            return child.wait_with_output().expect("read managed probe output");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().expect("reap managed probe");
            panic!("managed probe timed out: {output:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

const BOUNDARY_PROBE: &str = r#"
import ctypes
import errno
import os
import socket
import stat
import subprocess
import sys

role, unix_path, io_uring_setup, *host_namespaces = sys.argv[1:7]
endpoints = sys.stdin.readline().split() if role == "parent" else sys.argv[7:]
broker_port, host_port = map(int, endpoints)

def denied(label, operation, expected):
    try:
        operation()
    except OSError as error:
        assert error.errno == expected, (role, label, error)
    else:
        raise AssertionError((role, label, "unexpected success"))

for name, host in zip(("net", "pid", "user"), host_namespaces, strict=True):
    actual = os.readlink(f"/proc/self/ns/{name}")
    assert actual != host, (role, name, actual)

with open("/proc/self/status") as status_file:
    status = {key: value.strip() for key, _, value in (line.partition(":") for line in status_file)}
for key in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"):
    assert int(status[key], 16) == 0, (role, key, status[key])
assert status["NoNewPrivs"] == "1", (role, status["NoNewPrivs"])
assert status["Seccomp"] == "2", (role, status["Seccomp"])

# listdir includes its own directory FD, which is already closed here.
for fd in os.listdir("/proc/self/fd"):
    assert int(fd) <= 2 or not os.path.lexists(f"/proc/self/fd/{fd}"), (role, fd)

with open("/proc/net/dev") as devices:
    interfaces = [line.split(":")[0].strip() for line in devices if ":" in line]
assert interfaces == ["lo"], (role, interfaces)

def tcp_connect(address):
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as client:
        client.settimeout(1)
        if address[0] == "127.0.0.1":
            # A different source address prevents an ephemeral TCP self-connect.
            client.bind(("127.0.0.2", 0))
        client.connect(address)

denied("host loopback", lambda: tcp_connect(("127.0.0.1", host_port)), errno.ECONNREFUSED)
denied("non-loopback route", lambda: tcp_connect(("192.0.2.1", 443)), errno.ENETUNREACH)
for family in (socket.AF_INET, socket.AF_INET6):
    denied("UDP", lambda: socket.socket(family, socket.SOCK_DGRAM), errno.EPERM)
denied("raw socket", lambda: socket.socket(socket.AF_INET, socket.SOCK_RAW, socket.IPPROTO_TCP),
       errno.EPERM)

assert stat.S_ISSOCK(os.stat(unix_path).st_mode), (role, unix_path)
denied("Unix socket", lambda: socket.socket(socket.AF_UNIX, socket.SOCK_STREAM), errno.EPERM)
denied("Unix socketpair", socket.socketpair, errno.EPERM)

with open("/etc/resolv.conf") as config:
    assert config.readline().strip() == "nameserver 127.0.0.1"
# No UDP socket can be opened (checked above), and the resolver's TCP
# fallback cannot reach a host DNS server through the private namespace.
denied("TCP DNS", lambda: tcp_connect(("127.0.0.1", 53)), errno.ECONNREFUSED)
try:
    socket.getaddrinfo("managed-boundary.example.test.", 443, socket.AF_INET, socket.SOCK_STREAM)
except socket.gaierror as error:
    # glibc can translate a failed socket open into EAI_NONAME. This is
    # a secondary check, not the proof that both transports are blocked.
    assert error.errno in (socket.EAI_AGAIN, socket.EAI_FAIL, socket.EAI_SYSTEM, socket.EAI_NONAME), (role, error)
except OSError as error:
    # CPython exposes musl's EAI_SYSTEM as the original socket error.
    assert error.errno == errno.EPERM, (role, error)
else:
    raise AssertionError((role, "DNS unexpectedly resolved"))

libc = ctypes.CDLL(None, use_errno=True)
for label, call in (
    ("unshare", lambda: libc.unshare(0)),
    ("setns", lambda: libc.setns(-1, 0)),
    ("io_uring", lambda: libc.syscall(int(io_uring_setup), 0, ctypes.c_void_p())),
):
    result = call()
    assert (result, ctypes.get_errno()) == (-1, errno.EPERM), (role, label, result, ctypes.get_errno())

with socket.create_connection(("127.0.0.1", broker_port), timeout=1) as broker:
    broker.sendall(role.encode("ascii"))

if role == "parent":
    subprocess.run(
        [sys.executable, "-I", "-B", __file__, "child", unix_path, io_uring_setup,
         *host_namespaces, *endpoints],
        check=True,
        timeout=5,
    )
"#;

#[test]
fn managed_linux_boundary_parent_and_execed_child() {
    let _launcher_lock = LAUNCHER_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    require_bwrap_backend("managed_linux_boundary_parent_and_execed_child");
    let _launcher_env = select_launcher(&find_sandbox_launcher_for_test());
    let tmp = tempfile::tempdir().expect("managed workspace");
    let mut plan = loopback_plan(tmp.path());
    let workspace = tmp.path().join("workspace");
    let unix_path = workspace.join("host.sock");
    let _host_unix = UnixListener::bind(&unix_path).expect("live host Unix listener");
    let script = tmp.path().join("plugin/probe.py");
    std::fs::write(&script, BOUNDARY_PROBE).expect("write boundary probe");
    let resolver_config = tmp.path().join("resolv.conf");
    std::fs::write(
        &resolver_config,
        "nameserver 127.0.0.1\noptions timeout:1 attempts:1\n",
    )
    .expect("write local-only resolver config");
    plan.bwrap_args.extend([
        "--ro-bind".to_string(),
        resolver_config.display().to_string(),
        "/etc/resolv.conf".to_string(),
    ]);

    // The host and sandbox assign ports independently. Keep two host ports so
    // that one is always different from the port handed off by the launcher.
    let host_listeners = [(); 2]
        .map(|()| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("live host TCP listener"));
    let handoff = ManagedHandoff::bind().expect("bind handoff socket");
    handoff.prepare(&mut plan).expect("prepare managed plan");
    let mut args = vec![
        "-I".to_string(),
        "-B".to_string(),
        script.display().to_string(),
        "parent".to_string(),
        unix_path.display().to_string(),
        libc::SYS_io_uring_setup.to_string(),
    ];
    args.extend(NAMESPACES.map(|name| {
        std::fs::read_link(format!("/proc/self/ns/{name}"))
            .expect("host namespace")
            .display()
            .to_string()
    }));
    let mut command =
        make_sandboxed_command(Path::new(PYTHON), &args, &plan).expect("managed probe command");
    let mut child = spawn_probe(command.stdin(Stdio::piped()).env_remove("RES_OPTIONS"));
    let mut stdin = child.stdin.take().expect("managed probe stdin");
    let listener = match handoff.receive() {
        Ok(listener) => listener,
        Err(error) => {
            drop(stdin);
            let output = wait_for_probe(child);
            panic!("managed listener handoff failed: {error}: {output:?}");
        }
    };
    let broker_address = listener.local_addr().expect("managed listener address");
    assert_eq!(broker_address.ip(), Ipv4Addr::LOCALHOST);
    let host_port = host_listeners
        .iter()
        .map(|listener| listener.local_addr().expect("host listener address"))
        .map(|address| address.port())
        .find(|port| *port != broker_address.port())
        .expect("distinct host listener port");
    let sent = writeln!(stdin, "{} {host_port}", broker_address.port());
    drop(stdin);
    let output = wait_for_probe(child);
    sent.expect("send listener ports to the probe");
    assert!(output.status.success(), "managed probe failed: {output:?}");

    listener
        .set_nonblocking(true)
        .expect("poll managed listener after probe exit");
    for role in ["parent", "child"] {
        let (mut stream, peer) = listener.accept().expect("receive sandbox connection");
        assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .expect("set sandbox stream read timeout");
        let mut data = String::new();
        stream.read_to_string(&mut data).expect("read sandbox data");
        assert_eq!(data, role);
    }
    for listener in host_listeners {
        listener.set_nonblocking(true).expect("poll host listener");
        let error = listener.accept().expect_err("no host loopback connection");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }
}

#[test]
fn managed_linux_boundary_setup_failures_do_not_start_plugin() {
    let _launcher_lock = LAUNCHER_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    require_bwrap_backend("managed_linux_boundary_setup_failures_do_not_start_plugin");
    let launcher = find_sandbox_launcher_for_test();
    let tmp = tempfile::tempdir().expect("managed failure workspace");
    let marker = tmp.path().join("workspace/started");
    let args = [
        "-I".to_string(),
        "-B".to_string(),
        "-c".to_string(),
        "import pathlib, sys; pathlib.Path(sys.argv[1]).touch()".to_string(),
        marker.display().to_string(),
    ];

    let mut plan = loopback_plan(tmp.path());
    let handoff = ManagedHandoff::bind().expect("bind handoff socket");
    handoff.prepare(&mut plan).expect("prepare managed plan");
    {
        let _launcher_env = select_launcher(&tmp.path().join("missing-launcher"));
        let error = make_sandboxed_command(Path::new(PYTHON), &args, &plan)
            .expect_err("a missing launcher must prevent command construction");
        assert!(error.contains("TRANSIST_SANDBOX_LAUNCHER"), "{error}");
        assert!(!marker.exists(), "plugin started with no launcher");
    }

    let _launcher_env = select_launcher(&launcher);
    let mut command =
        make_sandboxed_command(Path::new(PYTHON), &args, &plan).expect("failed handoff command");
    let child = spawn_probe(&mut command);
    // Let bwrap mount the real socket and the launcher send the real listener.
    // A bad acknowledgement must still prevent exec.
    let mut pending = handoff.accept_until(Instant::now() + Duration::from_secs(5));
    if let Ok((peer, _listener)) = pending.as_mut() {
        peer.write_all(b"X").expect("reject listener");
    }
    let output = wait_for_probe(child);
    pending.unwrap_or_else(|error| panic!("launcher never reached handoff: {error}: {output:?}"));
    assert_eq!(output.status.code(), Some(2), "handoff failure: {output:?}");
    assert_eq!(output.stderr, b"transist-sandbox-launcher: setup failed\n");
    assert!(!marker.exists(), "plugin started without the handoff");

    let mut plan = loopback_plan(tmp.path());
    let handoff = ManagedHandoff::bind().expect("bind handoff socket");
    handoff.prepare(&mut plan).expect("prepare managed plan");
    plan.bwrap_args
        .extend(["--cap-drop".to_string(), "CAP_NET_ADMIN".to_string()]);
    let mut command =
        make_sandboxed_command(Path::new(PYTHON), &args, &plan).expect("failed isolation command");
    let output = wait_for_probe(spawn_probe(&mut command));
    assert_eq!(output.status.code(), Some(20), "{output:?}");
    assert!(!marker.exists(), "plugin started without network isolation");
}
