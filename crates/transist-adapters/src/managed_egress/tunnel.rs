// SPDX-License-Identifier: MPL-2.0
//! Bounded CONNECT, ClientHello, DNS and connect phases.

use super::{connect, destination, hello};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use transist_core::ports::ManagedLimit;

const PHASE: Duration = Duration::from_secs(5);
const ACCEPTED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Rejected(connect::Reject),
    Hello,
    Address,
    Limit(ManagedLimit),
    Transport,
}

async fn read_request(
    client: &mut TcpStream,
    password: &str,
    pairs: &[(String, u16)],
) -> Result<usize, Failure> {
    let mut buffer = vec![0; connect::MAX_HEADER + 1];
    let mut used = 0;
    loop {
        let count = client
            .read(&mut buffer[used..])
            .await
            .map_err(|_| Failure::Transport)?;
        used += count;
        let parsed = if count == 0 {
            Err(connect::Reject::Malformed)
        } else {
            connect::parse(&buffer[..used], password, pairs)
        };
        match parsed {
            Ok(Some(index)) => return Ok(index),
            Ok(None) => continue,
            Err(reason) => {
                let _ = client.write_all(reason.response()).await;
                return Err(Failure::Rejected(reason));
            }
        }
    }
}

async fn read_hello(client: &mut TcpStream, host: &str) -> Result<Vec<u8>, Failure> {
    // CONNECT succeeds locally. No destination lookup has happened yet.
    client
        .write_all(ACCEPTED)
        .await
        .map_err(|_| Failure::Transport)?;
    let mut buffer = vec![0; hello::MAX_HELLO];
    let mut used = 0;
    while used < buffer.len() {
        let count = client
            .read(&mut buffer[used..])
            .await
            .map_err(|_| Failure::Transport)?;
        if count == 0 {
            break;
        }
        used += count;
        if hello::check(&buffer[..used], host).map_err(|()| Failure::Hello)? {
            buffer.truncate(used);
            return Ok(buffer);
        }
    }
    Err(Failure::Hello)
}

/// Authenticate, verify the first TLS name and pin a single upstream connection.
/// Record the successful TCP connect before writing any TLS bytes.
pub(super) async fn establish(
    client: &mut TcpStream,
    password: &str,
    pairs: &[(String, u16)],
    network: &impl destination::Network,
    connected: impl FnOnce(usize),
) -> Result<TcpStream, Failure> {
    let index = timeout(PHASE, read_request(client, password, pairs))
        .await
        .map_err(|_| Failure::Limit(ManagedLimit::RequestTimeout))??;
    let (host, port) = &pairs[index];
    let hello = timeout(PHASE, read_hello(client, host))
        .await
        .map_err(|_| Failure::Limit(ManagedLimit::HelloTimeout))??;
    let address = timeout(PHASE, destination::pin(network, host, *port))
        .await
        .map_err(|_| Failure::Limit(ManagedLimit::DnsTimeout))?
        .map_err(|_| Failure::Address)?;
    let mut upstream = timeout(PHASE, network.dial(address))
        .await
        .map_err(|_| Failure::Limit(ManagedLimit::ConnectTimeout))?
        .map_err(|_| Failure::Transport)?;
    connected(index);
    timeout(PHASE, upstream.write_all(&hello))
        .await
        .map_err(|_| Failure::Limit(ManagedLimit::WriteTimeout))?
        .map_err(|_| Failure::Transport)?;
    Ok(upstream)
}
