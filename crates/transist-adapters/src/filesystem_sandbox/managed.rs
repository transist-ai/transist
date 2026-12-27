// SPDX-License-Identifier: MPL-2.0
//! Static backend checks and one-use managed sandbox resources.

use super::*;
use std::io;
use std::net::TcpListener;
use std::time::Instant;

const UNAVAILABLE: &str = crate::MANAGED_EGRESS_UNAVAILABLE_MESSAGE;

fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

pub(super) fn bwrap_path() -> Option<&'static str> {
    ["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .find(|path| executable(Path::new(path)))
}

/// Check version, architecture and handoff protocol without running the launcher.
/// The launcher path is trusted host configuration, just as for strict loopback.
pub(super) fn matching_launcher(path: &Path) -> bool {
    if !path.is_absolute() || !executable(path) {
        return false;
    }
    let abi = if cfg!(target_env = "musl") {
        "musl"
    } else {
        "gnu"
    };
    let marker = format!("transist-managed-v2:{abi}:{};", env!("CARGO_PKG_VERSION"));
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    bytes.starts_with(b"\x7fELF\x02\x01")
        && bytes.get(18..20) == Some(&[62, 0][..])
        && bytes
            .windows(marker.len())
            .any(|part| part == marker.as_bytes())
}

pub(crate) fn managed_backend_available() -> bool {
    match find_backend() {
        Some(Backend::SandboxExec) => {
            cfg!(all(target_os = "macos", target_arch = "aarch64"))
                && executable(Path::new("/usr/bin/sandbox-exec"))
        }
        Some(Backend::Bwrap) => {
            cfg!(all(
                target_os = "linux",
                target_arch = "x86_64",
                any(target_env = "gnu", target_env = "musl")
            )) && bwrap_path().is_some()
                && resolve_network_launcher()
                    .is_ok_and(|spec| matching_launcher(&spec.launcher_path))
        }
        None => false,
    }
}

/// A sandbox retains its listener or one-use Linux launcher channel.
pub(crate) struct ManagedSandbox {
    listener: Option<TcpListener>,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    handoff: std::sync::Mutex<Option<managed_handoff::ManagedHandoff>>,
}

impl ManagedSandbox {
    /// Clone the macOS listener before spawning; Linux supplies it after spawn.
    pub(crate) fn reserved_listener(&self) -> io::Result<Option<TcpListener>> {
        self.listener
            .as_ref()
            .map(TcpListener::try_clone)
            .transpose()
    }

    /// Complete the launcher exchange before sending any handshake frames.
    pub(crate) fn finish_probe(&self, deadline: Instant) -> io::Result<TcpListener> {
        if deadline <= Instant::now() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(listener) = self.reserved_listener()? {
            return Ok(listener);
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let deadline = Self::handoff_deadline(deadline);
            let (peer, listener) = self.accept_handoff(deadline)?;
            managed_handoff::acknowledge(peer, b"A", deadline)?;
            Ok(listener)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        Err(io::Error::other(UNAVAILABLE))
    }

    /// On Linux, start the broker with the verified listener and send its URL
    /// before the launcher can exec. macOS starts its broker before spawn.
    pub(crate) fn finish_invocation(
        &self,
        deadline: Instant,
        start: impl FnOnce(TcpListener) -> io::Result<String>,
    ) -> io::Result<()> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let deadline = Self::handoff_deadline(deadline);
            let (peer, listener) = self.accept_handoff(deadline)?;
            let port = listener.local_addr()?.port();
            let url = start(listener)?;
            managed_handoff::acknowledge_proxy(peer, &url, port, deadline)
        }
        #[cfg(all(target_os = "linux", not(target_arch = "x86_64")))]
        {
            let _ = (deadline, start);
            Err(io::Error::other(UNAVAILABLE))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (deadline, start);
            Ok(())
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn handoff_deadline(deadline: Instant) -> Instant {
        deadline.min(Instant::now() + std::time::Duration::from_secs(5))
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn accept_handoff(
        &self,
        deadline: Instant,
    ) -> io::Result<(std::os::unix::net::UnixStream, TcpListener)> {
        let handoff = self
            .handoff
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| io::Error::other(UNAVAILABLE))?;
        handoff.accept_until(deadline)
    }
}

pub(super) fn macos_rules(port: Option<u16>) -> String {
    let mut rules = String::from(
        "(deny network*)\n\
         (deny system-socket (socket-domain AF_INET6))\n\
         (deny mach-lookup (global-name \"com.apple.dnssd.service\"))\n",
    );
    if let Some(port) = port {
        // SBPL needs the localhost token and an explicit IPv4 restriction.
        rules.push_str(&format!("(allow network-outbound (require-all (socket-domain AF_INET) (remote tcp \"localhost:{port}\")))\n"));
    }
    rules
}

fn plan(
    filesystem: &FilesystemPolicy,
    network: &NetworkPolicy,
    context: &SandboxContext,
    mounts: RuntimeMountPolicy,
    port: Option<u16>,
) -> Result<SandboxPlan, String> {
    if network.mode != NetworkAccessMode::Managed
        || !crate::managed_egress_available(transist_protocol::AdapterKind::Process)
    {
        return Err(UNAVAILABLE.into());
    }
    network.validate_managed()?;
    let backend = find_backend().ok_or(UNAVAILABLE)?;
    let canonical = validate_context(filesystem, context)?;
    match backend {
        Backend::SandboxExec => sandbox_exec_profile(&canonical, filesystem, &macos_rules(port)),
        Backend::Bwrap => build_bwrap_plan(&canonical, filesystem, network, mounts),
    }
}

pub(super) fn validate(
    filesystem: &FilesystemPolicy,
    network: &NetworkPolicy,
    context: &SandboxContext,
) -> Result<SandboxPlan, String> {
    plan(
        filesystem,
        network,
        context,
        RuntimeMountPolicy::ValidateOnly,
        None,
    )
}

/// Construct the native boundary and retain the listener or one-use handoff.
pub(crate) fn prepare_managed_sandbox(
    filesystem: &FilesystemPolicy,
    network: &NetworkPolicy,
    context: &SandboxContext,
) -> Result<(SandboxPlan, ManagedSandbox), String> {
    if !crate::managed_egress_available(transist_protocol::AdapterKind::Process) {
        return Err(UNAVAILABLE.into());
    }
    network.validate_managed()?;
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let mut plan = plan(
            filesystem,
            network,
            context,
            RuntimeMountPolicy::Create,
            None,
        )?;
        let handoff = managed_handoff::ManagedHandoff::bind().map_err(|_| UNAVAILABLE)?;
        handoff.prepare(&mut plan).map_err(|_| UNAVAILABLE)?;
        Ok((
            plan,
            ManagedSandbox {
                listener: None,
                handoff: std::sync::Mutex::new(Some(handoff)),
            },
        ))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|_| UNAVAILABLE)?;
        let port = listener.local_addr().map_err(|_| UNAVAILABLE)?.port();
        let plan = plan(
            filesystem,
            network,
            context,
            RuntimeMountPolicy::Create,
            Some(port),
        )?;
        Ok((
            plan,
            ManagedSandbox {
                listener: Some(listener),
            },
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn managed_preflight_rejects_an_old_launcher_without_running_it() {
        let tmp = tempfile::tempdir().unwrap();
        let launcher = tmp.path().join("launcher");
        let marker = tmp.path().join("unexpected");
        std::fs::write(
            &launcher,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!matching_launcher(&launcher));
        assert!(!marker.exists());
        let mut old = b"\x7fELF\x02\x01".to_vec();
        old.resize(20, 0);
        old[18] = 62;
        let abi = if cfg!(target_env = "musl") {
            "musl"
        } else {
            "gnu"
        };
        old.extend_from_slice(
            format!("transist-managed-v1:{abi}:{};", env!("CARGO_PKG_VERSION")).as_bytes(),
        );
        std::fs::write(&launcher, old).unwrap();
        assert!(!matching_launcher(&launcher));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn managed_execution_reserves_macos_listener_before_spawn() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let sandbox = ManagedSandbox {
            listener: Some(listener),
        };
        let reserved = sandbox.reserved_listener().unwrap().unwrap();
        assert_eq!(reserved.local_addr().unwrap(), address);
        sandbox
            .finish_invocation(Instant::now(), |_| panic!("macOS starts before spawn"))
            .unwrap();
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn managed_execution_starts_only_after_a_verified_linux_handoff() {
        let sandbox = ManagedSandbox {
            listener: None,
            handoff: std::sync::Mutex::new(Some(managed_handoff::ManagedHandoff::bind().unwrap())),
        };
        assert!(sandbox.reserved_listener().unwrap().is_none());
        let error = sandbox
            .finish_invocation(Instant::now(), |_| panic!("no verified listener"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
