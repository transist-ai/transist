// SPDX-License-Identifier: MPL-2.0
//! Verify that cancellation drops in-flight operations before returning.

use super::{Broker, Network, hello};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hickory_resolver::proto::rr::Name;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(3);
const HOST: &str = "shutdown.example.test";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stall {
    Headers,
    Hello,
    Resolve,
    Dial,
    Relay,
}

struct Pending {
    stall: Stall,
    event: Sender<&'static str>,
    upstream: SocketAddr,
}

struct Guard<'a>(&'a Sender<&'static str>);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let _ = self.0.send("dropped");
    }
}

impl Pending {
    async fn pause(&self, phase: Stall) {
        if self.stall == phase {
            let _guard = Guard(&self.event);
            self.event.send("waiting").unwrap();
            std::future::pending::<()>().await;
        }
    }
}

impl Network for Pending {
    async fn resolve(&self, _: Name) -> io::Result<Vec<IpAddr>> {
        self.pause(Stall::Resolve).await;
        Ok(vec!["1.1.1.1".parse().unwrap()])
    }

    async fn dial(&self, _: SocketAddr) -> io::Result<tokio::net::TcpStream> {
        self.pause(Stall::Dial).await;
        let stream = tokio::net::TcpStream::connect(self.upstream).await?;
        self.event.send("connected").unwrap();
        Ok(stream)
    }
}

fn closed(stream: &mut TcpStream) {
    let mut buffer = [0; 1];
    match stream.read(&mut buffer) {
        Ok(0) => {}
        Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
        result => panic!("expected closed stream, got {result:?}"),
    }
}

fn check_shutdown(stall: Stall, use_deadline: bool) {
    let (event, events) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let network = Pending {
        stall,
        event,
        upstream: server.local_addr().unwrap(),
    };
    let password = "ba".repeat(32);
    let auth = STANDARD.encode(format!("transist:{password}"));
    let deadline = use_deadline.then(|| Instant::now() + Duration::from_millis(500));
    let broker = Broker::start(
        listener,
        password,
        vec![(HOST.into(), 443)],
        deadline,
        network,
        super::DEFAULT_CAPACITY,
    )
    .unwrap();
    broker.arm().unwrap();
    let mut client = TcpStream::connect(address).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    write!(client, "CONNECT {HOST}:443 HTTP/1.1\r\n").unwrap();
    if stall != Stall::Headers {
        write!(
            client,
            "Host: {HOST}:443\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
        )
        .unwrap();
        let mut response = [0; 39];
        client.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"HTTP/1.1 200 Connection Established\r\n\r\n");
    }
    let mut remote = None;
    if matches!(stall, Stall::Resolve | Stall::Dial | Stall::Relay) {
        let bytes = hello::fixture(HOST);
        client.write_all(&bytes).unwrap();
        let event = events.recv_timeout(WAIT).unwrap();
        if stall == Stall::Relay {
            assert_eq!(event, "connected");
            let (mut stream, _) = server.accept().unwrap();
            stream.set_read_timeout(Some(WAIT)).unwrap();
            let mut hello = vec![0; bytes.len()];
            stream.read_exact(&mut hello).unwrap();
            assert_eq!(hello, bytes);
            remote = Some(stream);
        } else {
            assert_eq!(event, "waiting");
        }
    }
    if use_deadline {
        closed(&mut client);
    }
    let start = Instant::now();
    broker.revoke();
    assert!(start.elapsed() < WAIT);
    if !use_deadline {
        closed(&mut client);
    }
    if let Some(mut upstream) = remote {
        closed(&mut upstream);
    }
    if matches!(stall, Stall::Resolve | Stall::Dial) {
        assert_eq!(events.try_recv().unwrap(), "dropped");
    }
    let stats = broker.snapshot();
    assert!(stats.complete);
    assert_eq!(stats.connected, [u64::from(stall == Stall::Relay)]);
    assert!(TcpListener::bind(address).is_err());
    assert!(broker.arm().is_err());
}

#[test]
fn managed_shutdown_revoke_joins_every_phase() {
    for phase in [
        Stall::Headers,
        Stall::Hello,
        Stall::Resolve,
        Stall::Dial,
        Stall::Relay,
    ] {
        check_shutdown(phase, false);
    }
}

#[test]
fn managed_shutdown_earlier_attempt_deadline_cancels_resolution() {
    check_shutdown(Stall::Resolve, true);
}
