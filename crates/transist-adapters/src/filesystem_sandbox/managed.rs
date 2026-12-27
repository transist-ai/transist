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
    let marker = format!("transist-managed-v1:{abi}:{};", env!("CARGO_PKG_VERSION"));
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

/// A probe retains the listener until child teardown and never starts a broker.
pub(crate) struct ManagedSandbox {
    listener: Option<TcpListener>,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    handoff: std::sync::Mutex<Option<managed_handoff::ManagedHandoff>>,
}

impl ManagedSandbox {
    /// Complete the launcher exchange before sending any handshake frames.
    pub(crate) fn finish_probe(&self, deadline: Instant) -> io::Result<TcpListener> {
        if deadline <= Instant::now() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(listener) = &self.listener {
            return listener.try_clone();
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            use std::io::Write;
            use std::time::Duration;
            let deadline = deadline.min(Instant::now() + Duration::from_secs(5));
            let handoff = self
                .handoff
                .lock()
                .unwrap()
                .take()
                .ok_or_else(|| io::Error::other(UNAVAILABLE))?;
            let (mut peer, listener) = handoff.accept_until(deadline)?;
            peer.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
            peer.write_all(b"A")?;
            Ok(listener)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        Err(io::Error::other(UNAVAILABLE))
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
        let mut old = [0; 128];
        old[..6].copy_from_slice(b"\x7fELF\x02\x01");
        old[18] = 62;
        std::fs::write(&launcher, old).unwrap();
        assert!(!matching_launcher(&launcher));
    }
}
