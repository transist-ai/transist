// SPDX-License-Identifier: MPL-2.0
//! Internal Linux sandbox launcher.
//!
//! `bubblewrap --unshare-net` creates a private network namespace, but may
//! raise its loopback interface. The required internal `--network-mode` selects
//! `none` (lower `lo`), `loopback` (raise `lo`), or `managed` (raise `lo` and
//! hand the host a private TCP listener). This launcher runs
//! as the sandbox's effective root with `CAP_NET_ADMIN` only in that namespace,
//! configures and verifies the interface, then drops the capability bounding set
//! and switches to the target uid/gid. It explicitly zeroes and verifies the
//! effective/permitted/inheritable sets (including the uid-0 case) before
//! `exec`-ing the plugin.
//!
//! The binary is small and Linux-only in function; on other platforms it fails
//! closed because interface configuration depends on Linux ioctls.

// SAFETY: OS-integration: Linux sandbox launcher uses libc for namespace checks,
// loopback setup, descriptor handoff, privilege drop, seccomp, and exec.
#![cfg_attr(not(clippy), deny(missing_docs))]
#![allow(unsafe_code)]

#[cfg(target_os = "linux")]
use std::ffi::CString;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(target_os = "linux")]
use std::os::unix::ffi::{OsStrExt, OsStringExt};

// Read by static validation without executing this file. Keep the protocol
// marker in the binary even when release packaging strips debug symbols.
#[cfg(target_env = "musl")]
const PROTOCOL: &str = concat!("transist-managed-v2:musl:", env!("CARGO_PKG_VERSION"), ";");
#[cfg(not(target_env = "musl"))]
const PROTOCOL: &str = concat!("transist-managed-v2:gnu:", env!("CARGO_PKG_VERSION"), ";");

const HELP: &str = "Internal Linux network sandbox launcher.\n\
Usage: transist-sandbox-launcher --network-mode <none|loopback|managed> <uid> <gid> <program> [args...]\n\
Must be invoked by the runtime inside a fresh private network and user namespace.\n\
Managed mode also requires a private PID namespace.\n\
Configures loopback, drops capabilities, and executes the plugin.\n\
Options: --help, -h; --version, -V";

/// Returns informational output without namespace setup or plugin execution.
fn informational_output(args: &[std::ffi::OsString]) -> Option<String> {
    if args.len() != 1 {
        return None;
    }
    match args[0].to_str()? {
        "--help" | "-h" => Some(format!("{HELP}\n{PROTOCOL}")),
        "--version" | "-V" => Some(format!(
            "transist-sandbox-launcher {}",
            env!("CARGO_PKG_VERSION")
        )),
        _ => None,
    }
}

/// Only strict namespace modes are accepted by this internal executable.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetworkMode {
    None,
    Loopback,
    Managed,
}

#[cfg(target_os = "linux")]
impl NetworkMode {
    fn parse(value: &std::ffi::OsStr) -> Result<Self, String> {
        match value.to_str() {
            Some("none") => Ok(Self::None),
            Some("loopback") => Ok(Self::Loopback),
            Some("managed") => Ok(Self::Managed),
            _ => Err(
                "invalid internal network mode; expected none, loopback, or managed".to_string(),
            ),
        }
    }
}

#[cfg(target_os = "linux")]
const MAX_CAPABILITY: libc::c_int = 63;

/// Linux capability protocol version 3 (covers all 64 capabilities).
#[cfg(target_os = "linux")]
const LINUX_CAPABILITY_VERSION_3: u32 = 0x20080522;

/// Kernel capability header (`__user_cap_header_struct` from
/// `<linux/capability.h>`).
#[cfg(target_os = "linux")]
#[repr(C)]
struct CapUserHeader {
    version: u32,
    pid: libc::c_int,
}

/// Kernel capability data word (`__user_cap_data_struct`). The v3 protocol
/// uses two consecutive words to cover the full 64-cap range.
#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CapUserData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(output) = informational_output(&args) {
        println!("{output}");
        return;
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("transist-sandbox-launcher: unsupported platform");
        std::process::exit(2);
    }
    #[cfg(target_os = "linux")]
    match run(args.into_iter()) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            // Keep dynamic setup details off stderr. Preflight uses the exit
            // status because stderr after exec belongs to the plugin.
            let code = launcher_error_exit_code(&error);
            eprintln!("transist-sandbox-launcher: setup failed");
            std::process::exit(code);
        }
    }
}

/// Returns a stable, non-secret exit code for a launcher setup failure.
#[cfg(target_os = "linux")]
fn launcher_error_exit_code(error: &str) -> i32 {
    if error.starts_with("SIOCGIFFLAGS")
        || error.starts_with("SIOCSIFFLAGS")
        || error.starts_with("failed to open AF_INET")
    {
        20
    } else if error.starts_with("PR_CAPBSET_DROP") {
        21
    } else if error.starts_with("PR_SET_NO_NEW_PRIVS") {
        22
    } else if error.starts_with("failed clearing")
        || error.starts_with("failed inspecting supplementary groups")
    {
        23
    } else if error.starts_with("failed switching to gid") {
        24
    } else if error.starts_with("failed switching to uid") {
        25
    } else if error.starts_with("capset") {
        26
    } else if error.starts_with("capget") || error.starts_with("CAP_NET_ADMIN is still") {
        27
    } else if error.starts_with("missing plugin program argument")
        || error.starts_with("plugin program path contains NUL byte")
        || error.starts_with("failed executing plugin")
    {
        28
    } else {
        2
    }
}

#[cfg(target_os = "linux")]
fn run(mut args: std::vec::IntoIter<std::ffi::OsString>) -> Result<i32, String> {
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--network-mode")) {
        return Err("missing --network-mode argument".to_string());
    }
    let mode = NetworkMode::parse(
        &args
            .next()
            .ok_or_else(|| "missing internal network mode argument".to_string())?,
    )?;
    let target_uid = args
        .next()
        .ok_or_else(|| "missing target uid argument".to_string())?
        .to_string_lossy()
        .parse::<u32>()
        .map_err(|e| format!("invalid target uid: {e}"))?;
    let target_gid = args
        .next()
        .ok_or_else(|| "missing target gid argument".to_string())?
        .to_string_lossy()
        .parse::<u32>()
        .map_err(|e| format!("invalid target gid: {e}"))?;

    if args.as_slice().is_empty() {
        return Err("missing plugin program argument".to_string());
    }
    if mode == NetworkMode::Managed {
        #[cfg(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            any(target_env = "gnu", target_env = "musl")
        ))]
        return managed::run(target_uid, target_gid, args);
        #[cfg(not(all(
            target_arch = "x86_64",
            target_pointer_width = "64",
            any(target_env = "gnu", target_env = "musl")
        )))]
        return Err("unsupported managed network ABI".to_string());
    }
    configure_loopback(mode)?;
    drop_capabilities(target_uid, target_gid)?;
    exec_plugin(args)
}

/// Sets and verifies `lo` in the current private namespace; any ioctl error
/// aborts setup before untrusted code can execute.
#[cfg(target_os = "linux")]
fn configure_loopback(mode: NetworkMode) -> Result<(), String> {
    // SAFETY: `libc::socket` takes integer arguments and returns a raw fd or -1;
    // the result is checked below and owned by `sock` until closed.
    let socket = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if socket < 0 {
        return Err("failed to open AF_INET datagram socket".to_string());
    }
    // SAFETY: the successful socket call returns a new, uniquely owned fd.
    // RAII closes it on every path without overwriting an ioctl's errno.
    let sock = unsafe { OwnedFd::from_raw_fd(socket) };

    // SAFETY: `std::mem::zeroed` initializes the stack `ifreq` struct with
    // zeroes; no pointers are dereferenced and every field is set before use.
    let mut ifreq: libc::ifreq = unsafe { std::mem::zeroed() };
    // Copy "lo\0" into ifr_name.
    let name_bytes = b"lo\0";
    for (index, byte) in name_bytes
        .iter()
        .take(libc::IFNAMSIZ.min(name_bytes.len()))
        .enumerate()
    {
        ifreq.ifr_name[index] = *byte as libc::c_char;
    }
    let ifreq_ptr = &mut ifreq as *mut libc::ifreq;

    // SAFETY: `ifreq_ptr` is a valid pointer to the live `ifreq` struct and
    // `sock` is an owned fd; the ioctl return code is checked below.
    if unsafe { libc::ioctl(sock.as_raw_fd(), libc::SIOCGIFFLAGS as _, ifreq_ptr) } < 0 {
        return Err(format!(
            "SIOCGIFFLAGS failed on lo: {}",
            std::io::Error::last_os_error()
        ));
    }

    // Link-layer flags live in ifr_ifru.ifru_flags (a `c_short`). The libc
    // constants are `c_int`; cast both sides explicitly.
    // SAFETY: `ifreq.ifr_ifru.ifru_flags` is a scalar read of a `c_short` field
    // from the ioctl-populated struct; the cast is explicit.
    let raw_flags = unsafe { ifreq.ifr_ifru.ifru_flags } as libc::c_int;
    let flags = match mode {
        NetworkMode::None => raw_flags & !libc::IFF_UP,
        NetworkMode::Loopback | NetworkMode::Managed => {
            raw_flags | libc::IFF_UP | libc::IFF_RUNNING
        }
    };
    ifreq.ifr_ifru.ifru_flags = flags as libc::c_short;
    // SAFETY: `ifreq_ptr` remains valid and `sock` remains owned; the ioctl
    // return code is checked below.
    if unsafe { libc::ioctl(sock.as_raw_fd(), libc::SIOCSIFFLAGS as _, ifreq_ptr) } < 0 {
        return Err(format!(
            "SIOCSIFFLAGS failed configuring lo for {mode:?}: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: the fd and ifreq remain valid; read back the kernel's flags rather
    // than assuming a successful set established the requested interface state.
    if unsafe { libc::ioctl(sock.as_raw_fd(), libc::SIOCGIFFLAGS as _, ifreq_ptr) } < 0 {
        return Err(format!(
            "SIOCGIFFLAGS failed verifying lo: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: the preceding ioctl populated this scalar union field.
    let is_up = unsafe { ifreq.ifr_ifru.ifru_flags } as libc::c_int & libc::IFF_UP != 0;
    if is_up != (mode != NetworkMode::None) {
        return Err(format!(
            "SIOCGIFFLAGS found unexpected lo state for {mode:?}"
        ));
    }
    Ok(())
}

/// Drops all capabilities, switches to the target uid/gid, and verifies that
/// the effective, permitted, and inheritable sets are empty.
///
/// Security properties enforced before `exec`:
/// - Every capability in the bounding set is dropped; `EINVAL` (cap beyond the
///   kernel's `CAP_LAST_CAP`) is treated as absent-and-safe; any other error is
///   fatal.
/// - `PR_SET_NO_NEW_PRIVS` prevents any future `exec` from regaining privilege;
///   failure is fatal.
/// - Effective, permitted, and inheritable capability sets are explicitly zeroed
///   via `capset` after the uid/gid switch (handles the uid-0 case where the uid
///   switch leaves sets unchanged, and clears the inheritable set which the uid
///   switch does not touch for non-root targets).
/// - `capget` verifies every capability is absent from all three
///   sets before `exec`.
#[cfg(target_os = "linux")]
fn drop_capabilities(target_uid: u32, target_gid: u32) -> Result<(), String> {
    // Drop every capability from the bounding set. EINVAL means the capability
    // does not exist on this kernel (beyond CAP_LAST_CAP) and is already absent.
    // Any other error indicates a missing CAP_SETPCAP or kernel misconfiguration
    // and is treated as a fatal security failure.
    for cap in 0..=MAX_CAPABILITY {
        // SAFETY: `PR_CAPBSET_DROP` is well-defined for capability numbers in
        // range; the remaining options are zero.
        let rc = unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINVAL) {
                // Capability index beyond CAP_LAST_CAP on this kernel; bounding
                // set does not include it.
                continue;
            }
            return Err(format!("PR_CAPBSET_DROP({cap}) failed: {err}"));
        }
    }

    // Refuse future privilege gain via exec.
    // SAFETY: `PR_SET_NO_NEW_PRIVS` takes one nonzero arg.
    let rc = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    if rc < 0 {
        return Err(format!(
            "PR_SET_NO_NEW_PRIVS failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    // Switch to the target gid then uid (dropping supplementary groups too).
    // For non-root targets, switching away from uid 0 clears the effective and
    // permitted sets; the capset below handles the uid-0 case and clears the
    // inheritable set for all targets.
    // SAFETY: pointers and uids are valid; these are the standard credential
    // syscalls.
    unsafe {
        clear_supplementary_groups()?;
        if libc::setresgid(
            target_gid as libc::gid_t,
            target_gid as libc::gid_t,
            target_gid as libc::gid_t,
        ) < 0
        {
            return Err(format!(
                "failed switching to gid: {}",
                std::io::Error::last_os_error()
            ));
        }
        if libc::setresuid(
            target_uid as libc::uid_t,
            target_uid as libc::uid_t,
            target_uid as libc::uid_t,
        ) < 0
        {
            return Err(format!(
                "failed switching to uid: {}",
                std::io::Error::last_os_error()
            ));
        }
    }

    // Explicitly zero effective, permitted, and inheritable capability sets.
    // setresuid clears E and P when switching away from uid 0, but does not
    // clear I; capset ensures all three are empty for every uid target,
    // including uid 0 where the uid switch would leave the sets unchanged.
    let zero_data = [CapUserData::default(); 2];
    let mut cap_hdr = CapUserHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    // SAFETY: cap_hdr and zero_data are valid stack allocations; SYS_capset
    // accepts a pointer to the header and a pointer to the two-word data array.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_capset,
            &mut cap_hdr as *mut CapUserHeader,
            zero_data.as_ptr(),
        )
    };
    if rc < 0 {
        return Err(format!(
            "capset (zero all capability sets) failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    // Verify no capability survives in any capability set before exec.
    verify_capabilities_dropped()
}

/// Replaces the launcher with the plugin, or returns an error.
#[cfg(target_os = "linux")]
fn exec_plugin(mut args: std::vec::IntoIter<std::ffi::OsString>) -> Result<i32, String> {
    let program = args
        .next()
        .ok_or_else(|| "missing plugin program argument".to_string())?;
    let program_c = CString::new(program.as_bytes().to_vec())
        .map_err(|_| "plugin program path contains NUL byte".to_string())?;
    let argv_c: Vec<CString> = std::iter::once(program_c.clone())
        .chain(args.filter_map(|arg| CString::new(arg.into_vec().to_vec()).ok()))
        .collect();
    let argv_ptrs: Vec<*const libc::c_char> = argv_c
        .iter()
        .map(|arg| arg.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();
    let argv = argv_ptrs.as_ptr();
    // SAFETY: `program_c` is still alive and `argv` is a NUL-terminated array
    // of valid pointers; `execv` replaces the image or returns an error.
    unsafe { libc::execv(program_c.as_ptr(), argv) };
    Err(format!(
        "failed executing plugin '{}': {}",
        program_c.to_string_lossy(),
        std::io::Error::last_os_error()
    ))
}

/// Clears supplementary groups before handing the sandbox to the plugin.
///
/// bwrap's fresh user namespace deliberately rejects `setgroups` after its
/// gid map is installed. In that namespace supplementary host groups are not
/// mapped and cannot grant access to the sandbox's bind mounts, so that
/// kernel-enforced refusal is safe. Any other failure remains fatal.
#[cfg(target_os = "linux")]
fn clear_supplementary_groups() -> Result<(), String> {
    // SAFETY: a null group-list pointer is valid when the count is zero. The
    // return value and errno are checked immediately.
    if unsafe { libc::setgroups(0, std::ptr::null()) } >= 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::EPERM) {
        return Err(format!("failed clearing supplementary groups: {error}"));
    }

    Ok(())
}

/// Reads the calling thread's capability sets via `capget` and returns `Err`
/// if any capability is present in any of the effective,
/// permitted, or inheritable sets.
///
/// This is the definitive post-drop verification: it catches the uid-0 case
/// where the uid switch alone leaves the capability sets intact.
#[cfg(target_os = "linux")]
fn verify_capabilities_dropped() -> Result<(), String> {
    let mut hdr = CapUserHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0, // 0 = calling thread
    };
    let mut data = [CapUserData::default(); 2];
    // SAFETY: hdr and data are valid stack allocations; SYS_capget reads the
    // capability sets of the calling thread into the provided buffers.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_capget,
            &mut hdr as *mut CapUserHeader,
            data.as_mut_ptr(),
        )
    };
    if rc < 0 {
        return Err(format!(
            "capget failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    if data
        .iter()
        .any(|word| word.effective != 0 || word.permitted != 0 || word.inheritable != 0)
    {
        return Err("capget found nonzero capability sets after drop".to_string());
    }
    Ok(())
}

#[cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    target_pointer_width = "64",
    any(target_env = "gnu", target_env = "musl")
))]
mod managed {
    use super::{MAX_CAPABILITY, NetworkMode, configure_loopback, drop_capabilities, exec_plugin};
    use std::ffi::{CStr, OsString};
    use std::fs::File;
    use std::io::{self, Read};
    use std::net::{Ipv4Addr, TcpListener};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    const HANDOFF_PATH: &str = "/run/transist-managed.sock";
    const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);
    const PROXY_PREFIX: &str = "http://transist:";
    const PROXY_PASSWORD_LEN: usize = 64;
    const MAX_PROXY_URL_LEN: usize =
        PROXY_PREFIX.len() + PROXY_PASSWORD_LEN + "@127.0.0.1:65535".len();

    // Namespace ioctl request numbers from <linux/nsfs.h> for x86_64.
    const NS_GET_USERNS: libc::Ioctl = 0xb701;
    const NS_GET_NSTYPE: libc::Ioctl = 0xb703;

    // Fixed inode numbers for the kernel's initial user and PID namespaces.
    const INIT_USER_NS_INODE: u64 = 0xefff_fffd;
    const INIT_PID_NS_INODE: u64 = 0xefff_fffc;

    /// Sets up the private listener, hands it off, and locks down the plugin.
    pub(super) fn run(
        target_uid: u32,
        target_gid: u32,
        args: std::vec::IntoIter<OsString>,
    ) -> Result<i32, String> {
        close_extra_descriptors()
            .map_err(|error| format!("managed close_range failed: {error}"))?;
        verify_namespaces().map_err(|error| format!("managed namespace check failed: {error}"))?;
        verify_only_loopback()?;
        configure_loopback(NetworkMode::Managed)?;
        let proxy_url = handoff_listener()
            .map_err(|error| format!("managed listener handoff failed: {error}"))?;
        drop_capabilities(target_uid, target_gid)?;
        verify_privileges()?;
        install_filter().map_err(|error| format!("managed seccomp setup failed: {error}"))?;
        match proxy_url {
            Some(url) => exec_with_proxy(args, &url),
            None => exec_plugin(args),
        }
    }

    fn exec_with_proxy(mut args: std::vec::IntoIter<OsString>, url: &str) -> Result<i32, String> {
        let program = args
            .next()
            .ok_or_else(|| "missing plugin program argument".to_string())?;
        // Keep execv's path rules: a bare name is relative to CWD.
        let path = if program.as_bytes().contains(&b'/') {
            Path::new(&program).to_path_buf()
        } else {
            Path::new(".").join(&program)
        };
        let error = Command::new(path)
            .arg0(program)
            .args(args)
            .env("HTTPS_PROXY", url)
            .env("https_proxy", url)
            .exec();
        Err(format!("failed executing plugin: {error}"))
    }

    fn close_extra_descriptors() -> io::Result<()> {
        // SAFETY: this single-threaded launcher owns its descriptor table. Keep
        // the trusted runtime's stdin, stdout, and stderr, and close all others.
        if unsafe { libc::syscall(libc::SYS_close_range, 3_u32, u32::MAX, 0_u32) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn open_namespace(path: &str, namespace_type: libc::c_int) -> io::Result<File> {
        let namespace = File::open(path)?;
        // SAFETY: the live fd is passed to a namespace ioctl that takes no pointer.
        if unsafe { libc::ioctl(namespace.as_raw_fd(), NS_GET_NSTYPE) } != namespace_type {
            return Err(io::Error::other("unexpected namespace type"));
        }
        Ok(namespace)
    }

    fn verify_namespaces() -> io::Result<()> {
        let user = open_namespace("/proc/self/ns/user", libc::CLONE_NEWUSER)?.metadata()?;
        let pid = open_namespace("/proc/self/ns/pid", libc::CLONE_NEWPID)?;
        if user.ino() == INIT_USER_NS_INODE || pid.metadata()?.ino() == INIT_PID_NS_INODE {
            return Err(io::Error::other("private user and PID namespaces required"));
        }

        let net = open_namespace("/proc/self/ns/net", libc::CLONE_NEWNET)?;
        // Compare both owners. An inherited PID namespace can also be private
        // relative to the machine, for example when bwrap runs in a container.
        let expected_owner = (user.dev(), user.ino());
        if namespace_owner(&pid)? != expected_owner || namespace_owner(&net)? != expected_owner {
            return Err(io::Error::other(
                "PID and network namespaces must belong to the private user namespace",
            ));
        }
        Ok(())
    }

    fn namespace_owner(namespace: &File) -> io::Result<(u64, u64)> {
        // SAFETY: this ioctl takes a live namespace fd and returns a new owned fd or -1.
        let owner_fd = unsafe { libc::ioctl(namespace.as_raw_fd(), NS_GET_USERNS) };
        if owner_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful ioctl returns a new fd owned by this process.
        let owner = File::from(unsafe { OwnedFd::from_raw_fd(owner_fd) }).metadata()?;
        Ok((owner.dev(), owner.ino()))
    }

    fn verify_only_loopback() -> Result<(), String> {
        // SAFETY: this libc call returns an owned, sentinel-terminated list or null.
        let interfaces = unsafe { libc::if_nameindex() };
        if interfaces.is_null() {
            return Err(format!(
                "managed interface check failed: {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: libc owns the allocation layout. A nonzero first index has a
        // valid C string and guarantees at least the following sentinel entry.
        let lo_only = unsafe {
            let first = &*interfaces;
            let lo_only = first.if_index != 0
                && CStr::from_ptr(first.if_name) == c"lo"
                && (*interfaces.add(1)).if_index == 0;
            libc::if_freenameindex(interfaces);
            lo_only
        };
        if !lo_only {
            return Err("managed network namespace must contain only lo".to_string());
        }
        Ok(())
    }

    fn handoff_listener() -> io::Result<Option<String>> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let deadline = Instant::now() + HANDOFF_TIMEOUT;
        let mut host = UnixStream::connect(HANDOFF_PATH)?;
        host.set_write_timeout(Some(remaining(deadline)?))?;
        send_listener(&host, &listener)?;
        await_ack(&mut host, port, deadline)
    }

    fn send_listener(host: &UnixStream, listener: &TcpListener) -> io::Result<()> {
        let mut byte = b'M';
        let mut payload = libc::iovec {
            iov_base: (&mut byte as *mut u8).cast(),
            iov_len: 1,
        };
        // SAFETY: zero clears the optional fields of the C message header.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        // SAFETY: these C headers can hold zero. Two headers provide aligned
        // storage for one header and one fd.
        let mut control: [libc::cmsghdr; 2] = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut payload;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        let fd_size = size_of::<libc::c_int>() as libc::c_uint;

        // SAFETY: msg_iov points to a live byte, and msg_control points to
        // aligned space large enough for CMSG_SPACE(fd_size) on this ABI.
        // The socket and the fd to send both stay open for the entire call.
        let sent = unsafe {
            message.msg_controllen = libc::CMSG_SPACE(fd_size) as _;
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_len = libc::CMSG_LEN(fd_size) as _;
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            libc::CMSG_DATA(header)
                .cast::<libc::c_int>()
                .write(listener.as_raw_fd());
            libc::sendmsg(host.as_raw_fd(), &message, libc::MSG_NOSIGNAL)
        };
        match sent {
            1 => Ok(()),
            -1 => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("listener handoff byte was not sent")),
        }
    }

    fn remaining(deadline: Instant) -> io::Result<Duration> {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }

    fn await_ack(
        host: &mut UnixStream,
        port: u16,
        deadline: Instant,
    ) -> io::Result<Option<String>> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing or invalid listener acknowledgement",
            )
        };
        host.set_read_timeout(Some(remaining(deadline)?))?;
        let mut byte = [0];
        if host.read(&mut byte)? != 1 {
            return Err(invalid());
        }
        match byte[0] {
            b'A' => {
                remaining(deadline)?;
                return Ok(None);
            }
            b'P' => {}
            _ => return Err(invalid()),
        }

        // EOF ends the frame. The extra byte lets us detect trailing data
        // even at the maximum URL length.
        let mut frame = [0; MAX_PROXY_URL_LEN + 1];
        let mut length = 0;
        loop {
            host.set_read_timeout(Some(remaining(deadline)?))?;
            let count = host.read(&mut frame[length..])?;
            if count == 0 {
                break;
            }
            length += count;
            if length == frame.len() {
                return Err(invalid());
            }
        }

        let url = std::str::from_utf8(&frame[..length]).map_err(|_| invalid())?;
        let endpoint = format!("@127.0.0.1:{port}");
        let password = url
            .strip_prefix(PROXY_PREFIX)
            .and_then(|value| value.strip_suffix(endpoint.as_str()))
            .ok_or_else(invalid)?;
        if password.len() != PROXY_PASSWORD_LEN
            || !password
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(invalid());
        }
        remaining(deadline)?;
        Ok(Some(url.to_owned()))
    }

    fn verify_privileges() -> Result<(), String> {
        // SAFETY: these prctl queries take integer arguments and no buffers.
        if unsafe { libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) } != 1 {
            return Err("PR_SET_NO_NEW_PRIVS was not verified".to_string());
        }
        // The already-verified empty permitted and inheritable sets imply an
        // empty ambient set. Check the separate capability bounding set too.
        for cap in 0..=MAX_CAPABILITY {
            let cap = cap as libc::c_ulong;
            // SAFETY: PR_CAPBSET_READ takes a capability index and no pointer.
            let present = unsafe { libc::prctl(libc::PR_CAPBSET_READ, cap, 0, 0, 0) };
            if present != 0
                && !(present == -1
                    && io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL))
            {
                return Err(format!("PR_CAPBSET_DROP could not verify capability {cap}"));
            }
        }
        Ok(())
    }

    // Offsets and audit architecture from the Linux seccomp and audit headers.
    const SYSCALL: u32 = 0;
    const ARCH: u32 = 4;
    const ARG0: u32 = 16;
    const ARG1: u32 = 24;
    const ARG2: u32 = 32;
    const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
    const X32_SYSCALL_BIT: u32 = 0x4000_0000;

    const LOAD: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    const EQ: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    const GE: u16 = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    const HAS_BITS: u16 = (libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K) as u16;
    const AND: u16 = (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K) as u16;
    const RETURN: u16 = (libc::BPF_RET | libc::BPF_K) as u16;

    const ALLOW: u32 = libc::SECCOMP_RET_ALLOW;
    const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;
    const DENY: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
    const UNSUPPORTED: u32 = libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32;

    const NAMESPACE_FLAGS: u32 = (libc::CLONE_NEWCGROUP
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWNET
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWUSER
        | libc::CLONE_NEWUTS) as u32
        | 0x80; // CLONE_NEWTIME
    const SOCKET_TYPE_MASK: u32 = !((libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u32);

    const fn op(code: u16, k: u32) -> libc::sock_filter {
        branch(code, k, 0, 0)
    }

    const fn branch(code: u16, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
        libc::sock_filter { code, jt, jf, k }
    }

    fn build_filter() -> Vec<libc::sock_filter> {
        let mut filter = vec![
            op(LOAD, ARCH),
            branch(EQ, AUDIT_ARCH_X86_64, 1, 0),
            op(RETURN, KILL),
            op(LOAD, SYSCALL),
            branch(GE, X32_SYSCALL_BIT, 0, 1),
            op(RETURN, KILL),
            // Old kernels also accept x32 calls in this range without the x32 bit.
            branch(GE, 512, 0, 2),
            branch(GE, 548, 1, 0),
            op(RETURN, KILL),
        ];
        for syscall in [
            libc::SYS_setns,
            libc::SYS_unshare,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
            libc::SYS_socketpair,
            libc::SYS_pidfd_getfd,
        ] {
            filter.extend([branch(EQ, syscall as u32, 0, 1), op(RETURN, DENY)]);
        }
        filter.extend([
            // clone3 hides flags behind a pointer. ENOSYS lets libc use clone.
            branch(EQ, libc::SYS_clone3 as u32, 0, 1),
            op(RETURN, UNSUPPORTED),
            branch(EQ, libc::SYS_clone as u32, 0, 4),
            op(LOAD, ARG0),
            branch(HAS_BITS, NAMESPACE_FLAGS, 0, 1),
            op(RETURN, DENY),
            op(RETURN, ALLOW),
            branch(EQ, libc::SYS_socket as u32, 1, 0),
            op(RETURN, ALLOW),
            // socket(2) takes int arguments. Their low words start at these
            // offsets on little-endian x86_64. Permit only IPv4/IPv6 TCP.
            op(LOAD, ARG0),
            branch(EQ, libc::AF_INET as u32, 2, 0),
            branch(EQ, libc::AF_INET6 as u32, 1, 0),
            op(RETURN, DENY),
            op(LOAD, ARG1),
            op(AND, SOCKET_TYPE_MASK),
            branch(EQ, libc::SOCK_STREAM as u32, 1, 0),
            op(RETURN, DENY),
            op(LOAD, ARG2),
            branch(EQ, 0, 1, 0),
            branch(EQ, libc::IPPROTO_TCP as u32, 0, 1),
            op(RETURN, ALLOW),
            op(RETURN, DENY),
        ]);
        filter
    }

    fn install_filter() -> io::Result<()> {
        let mut filter = build_filter();
        let program = libc::sock_fprog {
            len: u16::try_from(filter.len()).expect("fixed filter length fits u16"),
            filter: filter.as_mut_ptr(),
        };
        // SAFETY: the program and its filter array remain live while seccomp
        // copies them into the kernel. This launcher has only one thread.
        let result = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                0_u32,
                &program,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Write;
        use std::net::TcpStream;

        #[test]
        fn managed_handoff_sends_one_listening_ipv4_loopback_fd() {
            let (mut launcher, mut host) = UnixStream::pair().unwrap();
            let original = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let address = original.local_addr().unwrap();
            assert_ne!(address.port(), 0);
            send_listener(&launcher, &original).unwrap();
            drop(original);

            let mut byte = 0_u8;
            let mut payload = libc::iovec {
                iov_base: (&mut byte as *mut u8).cast(),
                iov_len: 1,
            };
            // SAFETY: zero clears the optional fields of the C message header.
            let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
            // SAFETY: these C headers can hold zero and provide aligned storage.
            let mut control: [libc::cmsghdr; 2] = unsafe { std::mem::zeroed() };
            message.msg_iov = &mut payload;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = size_of_val(&control) as _;

            // SAFETY: the live message has space for one payload byte and its
            // control data. Only read an fd after checking the returned header.
            let received = unsafe {
                assert_eq!(
                    libc::recvmsg(host.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC),
                    1
                );
                assert_eq!(message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC), 0);
                let header = libc::CMSG_FIRSTHDR(&message);
                assert!(!header.is_null());
                assert_eq!((*header).cmsg_level, libc::SOL_SOCKET);
                assert_eq!((*header).cmsg_type, libc::SCM_RIGHTS);
                assert_eq!(
                    (*header).cmsg_len,
                    libc::CMSG_LEN(size_of::<libc::c_int>() as _) as _
                );
                let fd = libc::CMSG_DATA(header).cast::<libc::c_int>().read();
                assert!(fd >= 0);
                let received = OwnedFd::from_raw_fd(fd);
                assert!(libc::CMSG_NXTHDR(&message, header).is_null());
                received
            };

            assert_eq!(byte, b'M');
            let received = TcpListener::from(received);
            assert_eq!(received.local_addr().unwrap(), address);
            let client = TcpStream::connect_timeout(&address, HANDOFF_TIMEOUT).unwrap();
            received.set_nonblocking(true).unwrap();
            let (_, peer) = received.accept().unwrap();
            assert_eq!(peer, client.local_addr().unwrap());
            host.write_all(b"A").unwrap();
            let deadline = Instant::now() + HANDOFF_TIMEOUT;
            assert_eq!(
                await_ack(&mut launcher, address.port(), deadline).unwrap(),
                None
            );
        }

        #[test]
        fn managed_ack_rejects_wrong_byte_eof_and_unresponsive_peer() {
            let (mut launcher, mut host) = UnixStream::pair().unwrap();
            let deadline = || Instant::now() + Duration::from_millis(20);
            host.write_all(b"X").unwrap();
            assert!(await_ack(&mut launcher, 8080, deadline()).is_err());
            host.write_all(b"Phttp://transist:").unwrap();
            let error = await_ack(&mut launcher, 8080, deadline()).unwrap_err();
            assert!(matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ));
            drop(host);
            assert!(await_ack(&mut launcher, 8080, deadline()).is_err());
        }

        #[test]
        fn managed_ack_requires_exact_proxy_url_for_its_listener() {
            let port = 65535;
            let password = "ab".repeat(PROXY_PASSWORD_LEN / 2);
            let url = format!("http://transist:{password}@127.0.0.1:{port}");
            let receive = |frame: &[u8]| {
                let (mut launcher, mut host) = UnixStream::pair().unwrap();
                host.write_all(frame).unwrap();
                drop(host);
                await_ack(&mut launcher, port, Instant::now() + HANDOFF_TIMEOUT)
            };
            assert_eq!(
                receive(format!("P{url}").as_bytes()).unwrap(),
                Some(url.clone())
            );
            let mut non_utf8 = format!("P{url}").into_bytes();
            non_utf8[1 + PROXY_PREFIX.len()] = 0xff;
            for frame in [
                format!("P{}", url.replace("65535", "65534")).into_bytes(),
                format!("Phttp://transist:{password}@127.0.0.1:065535").into_bytes(),
                format!("Phttp://transist:{password}@127.1.0.1:{port}").into_bytes(),
                format!("Phttp://user:{password}@127.0.0.1:{port}").into_bytes(),
                format!("Phttp://transist:{}@127.0.0.1:{port}", &password[..63]).into_bytes(),
                format!("Phttp://transist:{}z@127.0.0.1:{port}", &password[..63]).into_bytes(),
                format!(
                    "Phttp://transist:{}@127.0.0.1:{port}",
                    password.to_uppercase()
                )
                .into_bytes(),
                format!("P{url}\n").into_bytes(),
                format!("P{url}/").into_bytes(),
                non_utf8,
            ] {
                let error = receive(&frame).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert_eq!(
                    error.to_string(),
                    "missing or invalid listener acknowledgement"
                );
            }
        }

        // Interpret the same instructions the launcher installs, without
        // changing the test runner's seccomp policy.
        fn evaluate_filter(arch: u32, syscall: u32, args: [u32; 3]) -> u32 {
            let filter = build_filter();
            let mut accumulator = 0;
            let mut pc = 0;
            loop {
                let instruction = &filter[pc];
                pc += 1;
                let matched = match instruction.code {
                    LOAD => {
                        accumulator = match instruction.k {
                            ARCH => arch,
                            SYSCALL => syscall,
                            ARG0 => args[0],
                            ARG1 => args[1],
                            ARG2 => args[2],
                            offset => panic!("unexpected seccomp data offset {offset}"),
                        };
                        continue;
                    }
                    AND => {
                        accumulator &= instruction.k;
                        continue;
                    }
                    RETURN => return instruction.k,
                    EQ => accumulator == instruction.k,
                    GE => accumulator >= instruction.k,
                    HAS_BITS => accumulator & instruction.k != 0,
                    code => panic!("unexpected filter instruction {code}"),
                };
                let offset = if matched {
                    instruction.jt
                } else {
                    instruction.jf
                };
                pc += usize::from(offset);
            }
        }

        #[test]
        fn managed_filter_restricts_sockets_and_blocks_namespace_changes() {
            let evaluate = |syscall, args| evaluate_filter(AUDIT_ARCH_X86_64, syscall, args);
            let socket = libc::SYS_socket as u32;
            let stream = libc::SOCK_STREAM as u32;
            let ipv4 = libc::AF_INET as u32;
            let ipv6 = libc::AF_INET6 as u32;
            assert_eq!(evaluate(socket, [ipv4, stream, 0]), ALLOW);
            assert_eq!(
                evaluate(
                    socket,
                    [
                        ipv6,
                        stream | (libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK) as u32,
                        libc::IPPROTO_TCP as u32,
                    ],
                ),
                ALLOW
            );
            for args in [
                [libc::AF_UNIX as u32, stream, 0],
                [libc::AF_NETLINK as u32, stream, 0],
                [ipv4, libc::SOCK_DGRAM as u32, 0],
                [ipv6, libc::SOCK_RAW as u32, 0],
                [ipv4, stream, libc::IPPROTO_UDP as u32],
            ] {
                assert_eq!(evaluate(socket, args), DENY);
            }
            for syscall in [
                libc::SYS_socketpair,
                libc::SYS_setns,
                libc::SYS_unshare,
                libc::SYS_io_uring_setup,
                libc::SYS_io_uring_enter,
                libc::SYS_io_uring_register,
                libc::SYS_pidfd_getfd,
            ] {
                assert_eq!(evaluate(syscall as u32, [0; 3]), DENY);
            }
            assert_eq!(evaluate(libc::SYS_clone3 as u32, [0; 3]), UNSUPPORTED);
            let clone = libc::SYS_clone as u32;
            assert_eq!(evaluate(clone, [libc::SIGCHLD as u32, 0, 0]), ALLOW);
            for flag in [
                libc::CLONE_NEWCGROUP,
                libc::CLONE_NEWIPC,
                libc::CLONE_NEWNET,
                libc::CLONE_NEWNS,
                libc::CLONE_NEWPID,
                libc::CLONE_NEWUSER,
                libc::CLONE_NEWUTS,
                0x80, // CLONE_NEWTIME
            ] {
                assert_eq!(evaluate(clone, [(flag | libc::SIGCHLD) as u32, 0, 0]), DENY);
            }
            assert_eq!(evaluate(libc::SYS_execve as u32, [0; 3]), ALLOW);
        }

        #[test]
        fn managed_filter_rejects_compat_abis() {
            assert_eq!(evaluate_filter(0x4000_0003, 0, [0; 3]), KILL); // i386
            for syscall in [X32_SYSCALL_BIT | 41, 512, 547] {
                assert_eq!(evaluate_filter(AUDIT_ARCH_X86_64, syscall, [0; 3]), KILL);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn managed_network_mode_is_recognized() {
        assert_eq!(
            NetworkMode::parse("managed".as_ref()).unwrap(),
            NetworkMode::Managed
        );
    }

    #[test]
    fn internal_network_mode_is_required_and_rejects_unrestricted_modes() {
        assert_eq!(
            NetworkMode::parse("none".as_ref()).unwrap(),
            NetworkMode::None
        );
        assert_eq!(
            NetworkMode::parse("loopback".as_ref()).unwrap(),
            NetworkMode::Loopback
        );
        for value in ["", "any", "allowlist", "NONE"] {
            assert!(NetworkMode::parse(value.as_ref()).is_err());
        }
        for args in [
            vec!["0", "0", "/bin/true"],
            vec!["--network-mode"],
            vec!["--network-mode", "any", "0", "0", "/bin/true"],
            vec!["--network-mode", "none", "0", "0"],
        ] {
            assert!(
                run(args
                    .into_iter()
                    .map(std::ffi::OsString::from)
                    .collect::<Vec<_>>()
                    .into_iter())
                .is_err()
            );
        }
    }

    #[test]
    fn release_help_and_version_do_not_require_namespace_setup() {
        for flag in ["--version", "-V"] {
            assert_eq!(
                informational_output(&[flag.into()]),
                Some(format!(
                    "transist-sandbox-launcher {}",
                    env!("CARGO_PKG_VERSION")
                ))
            );
        }
        for flag in ["--help", "-h"] {
            let help = informational_output(&[flag.into()]).unwrap();
            assert!(help.contains("--network-mode <none|loopback|managed>"));
        }
        assert_eq!(
            informational_output(&["--version".into(), "0".into()]),
            None
        );
    }

    #[test]
    fn launcher_setup_errors_have_safe_distinct_exit_codes() {
        assert_eq!(
            launcher_error_exit_code("SIOCSIFFLAGS failed bringing up lo: Operation not permitted"),
            20
        );
        assert_eq!(
            launcher_error_exit_code(
                "SIOCSIFFLAGS failed configuring lo for None: Operation not permitted"
            ),
            20
        );
        assert_eq!(
            launcher_error_exit_code("SIOCGIFFLAGS failed verifying lo: No such device"),
            20
        );
        assert_eq!(
            launcher_error_exit_code("capget found nonzero capability sets after drop"),
            27
        );
        assert_eq!(
            launcher_error_exit_code("PR_CAPBSET_DROP(12) failed: Operation not permitted"),
            21
        );
        assert_eq!(
            launcher_error_exit_code(
                "failed clearing supplementary groups: Operation not permitted"
            ),
            23
        );
        assert_eq!(
            launcher_error_exit_code(
                "failed executing plugin '/bin/sh': No such file or directory"
            ),
            28
        );
        assert_eq!(launcher_error_exit_code("missing target uid argument"), 2);
        assert_eq!(
            launcher_error_exit_code("failed switching to gid: Operation not permitted"),
            24
        );
        assert_eq!(
            launcher_error_exit_code("failed switching to uid: Operation not permitted"),
            25
        );
    }
}
