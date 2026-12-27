// SPDX-License-Identifier: MPL-2.0
use super::connect::Reject;
use super::destination::Network;
use super::{Broker, hello};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hickory_resolver::Name;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const HOST: &str = "api.example.test";
const OTHER_HOST: &str = "other.example.test";
const PORT: u16 = 8443;
const OTHER_PORT: u16 = 9443;
const PASSWORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_PASSWORD: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const PUBLIC_IP: &str = "1.1.1.1";
const ACCEPTED: &[u8] = b"HTTP/1.1 200 Connection Established\r\n\r\n";
const WAIT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
enum Behavior {
    Serve(SocketAddr),
    PrivateAddress,
    Panic,
    HoldResolution,
    HoldDial,
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Resolve(String),
    Dial(SocketAddr),
    Cancelled,
}

#[derive(Clone)]
struct TestNetwork {
    behavior: Behavior,
    events: Arc<Mutex<Vec<Event>>>,
}

impl TestNetwork {
    fn new(behavior: Behavior) -> Self {
        Self {
            behavior,
            events: Arc::default(),
        }
    }

    fn record(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }

    fn assert_events(&self, expected: &[Event]) {
        assert_eq!(self.events.lock().unwrap().as_slice(), expected);
    }
}

struct RecordCancellation<'a>(&'a TestNetwork);

impl Drop for RecordCancellation<'_> {
    fn drop(&mut self) {
        self.0.record(Event::Cancelled);
    }
}

impl Network for TestNetwork {
    async fn resolve(&self, name: Name) -> io::Result<Vec<IpAddr>> {
        match self.behavior {
            Behavior::Panic => {
                self.record(Event::Resolve(name.to_ascii()));
                panic!("injected managed broker worker panic");
            }
            Behavior::HoldResolution => {
                let _cancellation = RecordCancellation(self);
                self.record(Event::Resolve(name.to_ascii()));
                std::future::pending().await
            }
            behavior => {
                self.record(Event::Resolve(name.to_ascii()));
                let ip = if matches!(behavior, Behavior::PrivateAddress) {
                    "127.0.0.1"
                } else {
                    PUBLIC_IP
                };
                Ok(vec![ip.parse().unwrap()])
            }
        }
    }

    async fn dial(&self, address: SocketAddr) -> io::Result<tokio::net::TcpStream> {
        match self.behavior {
            Behavior::HoldDial => {
                let _cancellation = RecordCancellation(self);
                self.record(Event::Dial(address));
                std::future::pending().await
            }
            Behavior::Serve(upstream) => {
                self.record(Event::Dial(address));
                tokio::net::TcpStream::connect(upstream).await
            }
            _ => {
                self.record(Event::Dial(address));
                Err(io::Error::other("unexpected upstream dial"))
            }
        }
    }
}

fn start(network: &TestNetwork, password: &str, pairs: &[(&str, u16)]) -> (SocketAddr, Broker) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let pairs = pairs
        .iter()
        .map(|&(host, port)| (host.to_string(), port))
        .collect();
    let broker =
        Broker::start(listener, password.to_string(), pairs, None, network.clone()).unwrap();
    (address, broker)
}

fn wait_for(description: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out: {description}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn bounded(stream: TcpStream) -> TcpStream {
    stream.set_read_timeout(Some(WAIT)).unwrap();
    stream.set_write_timeout(Some(WAIT)).unwrap();
    stream
}

fn client(address: SocketAddr) -> TcpStream {
    bounded(TcpStream::connect_timeout(&address, WAIT).unwrap())
}

fn upstream() -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn accept(listener: &TcpListener) -> TcpStream {
    let mut upstream = None;
    wait_for("upstream connection", || match listener.accept() {
        Ok((socket, _)) => {
            upstream = Some(socket);
            true
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
        Err(error) => panic!("upstream accept failed: {error}"),
    });
    let upstream = upstream.unwrap();
    upstream.set_nonblocking(false).unwrap();
    bounded(upstream)
}

fn request(host: &str, port: u16, password: &str) -> String {
    let auth = STANDARD.encode(format!("transist:{password}"));
    format!(
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
    )
}

fn send_connect(address: SocketAddr, host: &str, port: u16, password: &str) -> TcpStream {
    let mut stream = client(address);
    stream
        .write_all(request(host, port, password).as_bytes())
        .unwrap();
    stream
}

fn expect_bytes(stream: &mut TcpStream, expected: &[u8]) {
    let mut actual = vec![0; expected.len()];
    stream.read_exact(&mut actual).unwrap();
    assert_eq!(actual, expected);
}

fn expect_closed(stream: &mut TcpStream) {
    match stream.read(&mut [0]) {
        Ok(0) => {}
        Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
        result => panic!("expected closed stream, got {result:?}"),
    }
}

fn expect_inactive(address: SocketAddr) {
    let probe_timeout = Duration::from_millis(150);
    let mut probe = match TcpStream::connect_timeout(&address, probe_timeout) {
        Ok(probe) => probe,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::TimedOut
            ) =>
        {
            return;
        }
        Err(error) => panic!("connecting to inactive broker: {error}"),
    };
    probe.set_read_timeout(Some(probe_timeout)).unwrap();
    probe.set_write_timeout(Some(probe_timeout)).unwrap();
    if let Err(error) = probe.write_all(request(HOST, PORT, PASSWORD).as_bytes()) {
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
            ),
            "writing to inactive broker: {error}"
        );
        return;
    }
    match probe.read(&mut [0]) {
        Ok(0) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::WouldBlock
            ) => {}
        result => panic!("inactive broker answered CONNECT: {result:?}"),
    }
}

fn expect_rejection(address: SocketAddr, host: &str, port: u16, password: &str, reason: Reject) {
    let mut stream = send_connect(address, host, port, password);
    expect_bytes(&mut stream, reason.response());
    expect_closed(&mut stream);
}

fn expect_no_upstream(listener: &TcpListener) {
    assert!(matches!(
        listener.accept(),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock
    ));
}

fn start_tunnel(address: SocketAddr, host: &str, port: u16, password: &str) -> TcpStream {
    let mut stream = send_connect(address, host, port, password);
    expect_bytes(&mut stream, ACCEPTED);
    stream.write_all(&hello::fixture(host)).unwrap();
    stream
}

fn resolved(host: &str) -> Event {
    Event::Resolve(format!("{host}."))
}

fn dialled(port: u16) -> Event {
    Event::Dial(SocketAddr::new(PUBLIC_IP.parse().unwrap(), port))
}

#[test]
fn managed_broker_closed_armed_revoked_cannot_restart() {
    let listener = upstream();
    let network = TestNetwork::new(Behavior::Serve(listener.local_addr().unwrap()));
    let (address, broker) = start(
        &network,
        PASSWORD,
        &[(OTHER_HOST, OTHER_PORT), (HOST, PORT)],
    );
    expect_inactive(address);
    expect_no_upstream(&listener);
    network.assert_events(&[]);
    assert_eq!(broker.snapshot().connected, [0, 0]);

    broker.arm().unwrap();
    let mut stream = start_tunnel(address, HOST, PORT, PASSWORD);
    let mut upstream = accept(&listener);
    expect_bytes(&mut upstream, &hello::fixture(HOST));
    stream.write_all(b"request").unwrap();
    expect_bytes(&mut upstream, b"request");
    upstream.write_all(b"response").unwrap();
    expect_bytes(&mut stream, b"response");

    broker.revoke();
    expect_closed(&mut stream);
    expect_closed(&mut upstream);
    broker.revoke();
    assert!(broker.arm().is_err());
    expect_inactive(address);
    expect_no_upstream(&listener);
    assert_eq!(
        TcpListener::bind(address).unwrap_err().kind(),
        io::ErrorKind::AddrInUse
    );
    network.assert_events(&[resolved(HOST), dialled(PORT)]);
    let stats = broker.snapshot();
    assert_eq!(stats.connected, [0, 1]);
    assert_eq!(stats.authority, 0);
    assert_eq!(stats.hello, 0);
    assert_eq!(stats.address, 0);
    assert_eq!(stats.limit, 0);
    assert!(stats.complete);
    assert!(!stats.policy_denied);
    assert!(!stats.transport_failed);
}

#[test]
fn managed_broker_rejects_ninth_connection_without_evicting_partial_headers() {
    let network = TestNetwork::new(Behavior::PrivateAddress);
    let (address, broker) = start(&network, PASSWORD, &[(HOST, PORT)]);
    broker.arm().unwrap();
    let mut partial: Vec<_> = (0..8)
        .map(|_| {
            let mut stream = client(address);
            stream.write_all(b"CONNECT ").unwrap();
            stream
        })
        .collect();

    expect_closed(&mut client(address));
    wait_for("saturation count", || broker.snapshot().limit == 1);
    let full_request = request(HOST, PORT, PASSWORD);
    for stream in &mut partial {
        stream
            .write_all(full_request.strip_prefix("CONNECT ").unwrap().as_bytes())
            .unwrap();
        expect_bytes(stream, ACCEPTED);
    }

    broker.revoke();
    for stream in &mut partial {
        expect_closed(stream);
    }
    network.assert_events(&[]);
    let stats = broker.snapshot();
    assert_eq!(stats.limit, 1);
    assert_eq!(stats.connected, [0]);
    assert!(stats.complete);
}

#[test]
fn managed_broker_revoke_cancels_pending_resolution_and_dial() {
    for behavior in [Behavior::HoldResolution, Behavior::HoldDial] {
        let network = TestNetwork::new(behavior);
        let (address, broker) = start(&network, PASSWORD, &[(HOST, PORT)]);
        broker.arm().unwrap();
        let mut stream = start_tunnel(address, HOST, PORT, PASSWORD);
        let mut events = vec![resolved(HOST)];
        if matches!(behavior, Behavior::HoldDial) {
            events.push(dialled(PORT));
        }
        wait_for("pending network phase", || {
            network.events.lock().unwrap().as_slice() == events.as_slice()
        });

        broker.revoke();
        expect_closed(&mut stream);
        events.push(Event::Cancelled);
        network.assert_events(&events);
        assert_eq!(broker.snapshot().connected, [0]);
        assert_eq!(broker.snapshot().limit, 0);
    }
}

#[test]
fn managed_broker_worker_panic_closes_and_marks_evidence_incomplete() {
    let network = TestNetwork::new(Behavior::Panic);
    let (address, broker) = start(&network, PASSWORD, &[(HOST, PORT)]);
    broker.arm().unwrap();
    let mut stream = start_tunnel(address, HOST, PORT, PASSWORD);
    expect_closed(&mut stream);
    wait_for("worker panic evidence", || {
        broker.snapshot().transport_failed
    });
    assert!(broker.arm().is_err());
    expect_inactive(address);
    broker.revoke();

    network.assert_events(&[resolved(HOST)]);
    let stats = broker.snapshot();
    assert_eq!(stats.connected, [0]);
    assert!(!stats.complete);
    assert!(stats.transport_failed);
}

#[test]
fn managed_broker_concurrent_attempts_keep_credentials_pairs_and_tunnels_separate() {
    let first_listener = upstream();
    let second_listener = upstream();
    let first_network = TestNetwork::new(Behavior::Serve(first_listener.local_addr().unwrap()));
    let second_network = TestNetwork::new(Behavior::Serve(second_listener.local_addr().unwrap()));
    let (first_address, first) = start(&first_network, PASSWORD, &[(HOST, PORT)]);
    let (second_address, second) =
        start(&second_network, OTHER_PASSWORD, &[(OTHER_HOST, OTHER_PORT)]);
    first.arm().unwrap();
    second.arm().unwrap();

    expect_rejection(
        first_address,
        HOST,
        PORT,
        OTHER_PASSWORD,
        Reject::Authentication,
    );
    expect_rejection(
        second_address,
        OTHER_HOST,
        OTHER_PORT,
        PASSWORD,
        Reject::Authentication,
    );
    let first_authority = first.snapshot().authority;
    let second_authority = second.snapshot().authority;
    expect_rejection(
        first_address,
        OTHER_HOST,
        OTHER_PORT,
        PASSWORD,
        Reject::Authority,
    );
    expect_rejection(
        second_address,
        OTHER_HOST,
        PORT,
        OTHER_PASSWORD,
        Reject::Authority,
    );
    assert_eq!(first.snapshot().authority, first_authority + 1);
    assert_eq!(second.snapshot().authority, second_authority + 1);
    first_network.assert_events(&[]);
    second_network.assert_events(&[]);

    let mut first_client = start_tunnel(first_address, HOST, PORT, PASSWORD);
    let mut second_client = start_tunnel(second_address, OTHER_HOST, OTHER_PORT, OTHER_PASSWORD);
    let mut first_upstream = accept(&first_listener);
    let mut second_upstream = accept(&second_listener);
    expect_bytes(&mut first_upstream, &hello::fixture(HOST));
    expect_bytes(&mut second_upstream, &hello::fixture(OTHER_HOST));

    first_client.write_all(b"first").unwrap();
    first_client.shutdown(Shutdown::Write).unwrap();
    expect_bytes(&mut first_upstream, b"first");
    assert_eq!(first_upstream.read(&mut [0]).unwrap(), 0);
    first_upstream.write_all(b"reply after FIN").unwrap();
    first_upstream.shutdown(Shutdown::Write).unwrap();
    expect_bytes(&mut first_client, b"reply after FIN");
    assert_eq!(first_client.read(&mut [0]).unwrap(), 0);
    first.revoke();

    second_client.write_all(b"second").unwrap();
    expect_bytes(&mut second_upstream, b"second");
    second_upstream.write_all(b"still armed").unwrap();
    expect_bytes(&mut second_client, b"still armed");
    second.revoke();
    expect_closed(&mut second_client);
    expect_closed(&mut second_upstream);

    first_network.assert_events(&[resolved(HOST), dialled(PORT)]);
    second_network.assert_events(&[resolved(OTHER_HOST), dialled(OTHER_PORT)]);
    for broker in [&first, &second] {
        let stats = broker.snapshot();
        assert_eq!(stats.connected, [1]);
        assert!(stats.complete);
        assert!(stats.policy_denied);
        assert!(!stats.transport_failed);
    }
}

#[test]
fn managed_broker_counts_hello_and_address_denials_without_connecting() {
    let network = TestNetwork::new(Behavior::PrivateAddress);
    let (address, broker) = start(&network, PASSWORD, &[(HOST, PORT)]);
    broker.arm().unwrap();

    let mut wrong_hello = send_connect(address, HOST, PORT, PASSWORD);
    expect_bytes(&mut wrong_hello, ACCEPTED);
    wrong_hello.write_all(&hello::fixture(OTHER_HOST)).unwrap();
    expect_closed(&mut wrong_hello);
    network.assert_events(&[]);

    let mut private_address = start_tunnel(address, HOST, PORT, PASSWORD);
    expect_closed(&mut private_address);
    broker.revoke();
    network.assert_events(&[resolved(HOST)]);
    let stats = broker.snapshot();
    assert_eq!(stats.connected, [0]);
    assert_eq!(stats.authority, 0);
    assert_eq!(stats.hello, 1);
    assert_eq!(stats.address, 1);
    assert_eq!(stats.limit, 0);
    assert!(stats.complete);
    assert!(stats.policy_denied);
    assert!(!stats.transport_failed);
}
