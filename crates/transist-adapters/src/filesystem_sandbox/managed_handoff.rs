// SPDX-License-Identifier: MPL-2.0
//! One-use channel for a listener created inside the launcher's private network.

use super::{Backend, LinuxNetworkMode, SandboxPlan};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SocketType};
use rustix::net::{ipproto, recvmsg, sockopt};
#[cfg(test)]
use std::io::Write;
use std::io::{self, Error, ErrorKind, IoSliceMut};
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

const SOCKET: &str = "/run/transist-managed.sock";

pub(super) struct ManagedHandoff {
    channel: UnixListener,
    directory: tempfile::TempDir,
}

impl ManagedHandoff {
    /// Create a private socket before bwrap resolves the bind source.
    pub(super) fn bind() -> io::Result<Self> {
        let directory = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let channel = UnixListener::bind(directory.path().join("handoff"))?;
        channel.set_nonblocking(true)?;
        Ok(Self { channel, directory })
    }

    /// Narrow a private loopback plan before constructing the launcher command.
    pub(super) fn prepare(&self, plan: &mut SandboxPlan) -> io::Result<()> {
        if plan.backend != Backend::Bwrap
            || !matches!(
                plan.launcher_network_mode,
                Some(LinuxNetworkMode::Loopback | LinuxNetworkMode::Managed)
            )
        {
            return Err(Error::other("managed handoff needs private loopback"));
        }
        let path = self.directory.path().join("handoff").canonicalize()?;
        let source = path
            .to_str()
            .ok_or_else(|| Error::other("invalid socket path"))?;
        plan.bwrap_args
            .extend(["--unshare-pid", "--ro-bind", source, SOCKET].map(str::to_owned));
        plan.launcher_network_mode = Some(LinuxNetworkMode::Managed);
        Ok(())
    }

    /// Consume the channel and acknowledge only a verified private listener.
    #[cfg(test)]
    pub(super) fn receive(self) -> io::Result<TcpListener> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut peer, listener) = self.accept_until(deadline)?;
        peer.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        peer.write_all(b"A")?;
        Ok(listener)
    }

    /// Validate the listener and close the one-use channel before the ACK.
    pub(super) fn accept_until(self, deadline: Instant) -> io::Result<(UnixStream, TcpListener)> {
        let remaining = || {
            deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| Error::from(ErrorKind::TimedOut))
        };
        let mut fds = [PollFd::new(&self.channel, PollFlags::IN)];
        let timeout = Timespec::try_from(remaining()?).map_err(Error::other)?;
        if poll(&mut fds, Some(&timeout))? == 0 {
            return Err(ErrorKind::TimedOut.into());
        }
        let (peer, _) = self.channel.accept()?;
        peer.set_read_timeout(Some(remaining()?))?;
        let listener = receive_listener(&peer)?;
        if network_cookie(&listener)? == network_cookie(&self.channel)? {
            return Err(Error::other("refusing host network listener"));
        }
        listener.set_nonblocking(true)?;
        Ok((peer, listener))
    }
}

fn receive_listener(peer: &UnixStream) -> io::Result<TcpListener> {
    let mut tag = [0; 2];
    let mut storage = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut storage);
    let msg = recvmsg(
        peer,
        &mut [IoSliceMut::new(&mut tag)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let invalid = || Error::new(ErrorKind::InvalidData, "invalid managed listener handoff");
    if msg.bytes != 1
        || tag[0] != b'M'
        || msg
            .flags
            .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
    {
        return Err(invalid());
    }
    // The ancillary buffer owns all received FDs, including extras on error.
    let mut messages = control.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut rights)) = messages.next() else {
        return Err(invalid());
    };
    let fd = rights.next().ok_or_else(invalid)?;
    if rights.next().is_some()
        || messages.next().is_some()
        || sockopt::socket_type(&fd)? != SocketType::STREAM
        || sockopt::socket_protocol(&fd)? != Some(ipproto::TCP)
        || !sockopt::socket_acceptconn(&fd)?
    {
        return Err(invalid());
    }
    let listener = TcpListener::from(fd);
    let address = listener.local_addr()?;
    if address.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) || address.port() == 0 {
        return Err(invalid());
    }
    Ok(listener)
}

fn network_cookie(socket: &impl AsRawFd) -> io::Result<u64> {
    let mut cookie = 0u64;
    let size = size_of::<u64>() as libc::socklen_t;
    let mut len = size;
    // SAFETY: the borrowed descriptor stays open; both output pointers refer
    // to live, aligned values and len is the exact size of the cookie.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NETNS_COOKIE,
            (&raw mut cookie).cast(),
            &raw mut len,
        )
    };
    if rc < 0 {
        return Err(Error::last_os_error());
    }
    if len != size || cookie == 0 {
        return Err(Error::other("unverified socket namespace"));
    }
    Ok(cookie)
}

#[test]
fn managed_linux_boundary_rejects_bad_descriptors_before_ack() {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
    use std::io::{IoSlice, Read};
    use std::os::fd::AsFd;

    let host = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let ipv6 = TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)).unwrap();
    let (stream, _other) = UnixStream::pair().unwrap();
    for (fds, expected) in [
        (vec![host.as_fd()], ErrorKind::Other),
        (vec![ipv6.as_fd()], ErrorKind::InvalidData),
        (vec![stream.as_fd()], ErrorKind::InvalidData),
        (vec![host.as_fd(); 2], ErrorKind::InvalidData),
        (vec![host.as_fd(); 4], ErrorKind::InvalidData),
    ] {
        let handoff = ManagedHandoff::bind().unwrap();
        let mut peer = UnixStream::connect(handoff.directory.path().join("handoff")).unwrap();
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        sendmsg(
            &peer,
            &[IoSlice::new(b"M")],
            &mut control,
            SendFlags::empty(),
        )
        .unwrap();
        let error = handoff.receive().unwrap_err();
        assert_eq!(error.kind(), expected, "{error}");
        assert_eq!(peer.read(&mut [0]).unwrap(), 0, "unexpected ack");
    }
}
