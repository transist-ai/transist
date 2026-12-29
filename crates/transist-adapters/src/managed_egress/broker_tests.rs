// SPDX-License-Identifier: MPL-2.0
use super::connect::Reject;
use super::destination::Network;
use super::{Broker, hello};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hickory_resolver::proto::rr::Name;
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
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Resolve(String),
    Dial(SocketAddr),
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

impl Network for TestNetwork {
    async fn resolve(&self, name: Name) -> io::Result<Vec<IpAddr>> {
        self.record(Event::Resolve(name.to_ascii()));
        let ip = match self.behavior {
            Behavior::Serve(_) => PUBLIC_IP,
            Behavior::PrivateAddress => "127.0.0.1",
            Behavior::Panic => panic!("injected managed broker worker panic"),
        };
        Ok(vec![ip.parse().unwrap()])
    }

    async fn dial(&self, address: SocketAddr) -> io::Result<tokio::net::TcpStream> {
        self.record(Event::Dial(address));
        let Behavior::Serve(upstream) = self.behavior else {
            return Err(io::Error::other("unexpected upstream dial"));
        };
        tokio::net::TcpStream::connect(upstream).await
    }
}

fn start(network: &TestNetwork, password: &str, pairs: &[(&str, u16)]) -> (SocketAddr, Broker) {
    start_with_capacity(network, password, pairs, super::DEFAULT_CAPACITY)
}

fn start_with_capacity(
    network: &TestNetwork,
    password: &str,
    pairs: &[(&str, u16)],
    capacity: usize,
) -> (SocketAddr, Broker) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let pairs = pairs
        .iter()
        .map(|&(host, port)| (host.to_string(), port))
        .collect();
    let broker = Broker::start(
        listener,
        password.to_string(),
        pairs,
        None,
        network.clone(),
        capacity,
    )
    .unwrap();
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
    assert_eq!(stats.diagnostics.transport_errors, 0);
}

#[test]
fn managed_broker_capacity_rejects_invalid_host_settings() {
    for bad in ["0", "-1", "129", "1.5", "", "many"] {
        assert!(super::parse_capacity(Some(bad.as_ref())).is_err());
    }
    for n in [1, 128] {
        assert_eq!(
            super::parse_capacity(Some(n.to_string().as_ref())).unwrap(),
            n
        );
    }
}

#[test]
fn managed_broker_accepts_bursts_and_enforces_the_configured_limit() {
    assert_capacity(super::parse_capacity(None).unwrap(), 32);
    assert_capacity(super::parse_capacity(Some("3".as_ref())).unwrap(), 3);
}

fn assert_capacity(capacity: usize, expected: usize) {
    let network = TestNetwork::new(Behavior::PrivateAddress);
    let (address, broker) = start_with_capacity(&network, PASSWORD, &[(HOST, PORT)], capacity);
    broker.arm().unwrap();
    let mut partial: Vec<_> = (0..expected)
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
    assert_eq!(stats.diagnostics.limits[&super::ManagedLimit::Capacity], 1);
    assert_eq!(stats.connected, [0]);
    assert!(stats.complete);
    assert_eq!(stats.diagnostics.transport_errors, 0);
}

#[test]
fn managed_broker_worker_panic_closes_and_marks_evidence_incomplete() {
    let network = TestNetwork::new(Behavior::Panic);
    let (address, broker) = start(&network, PASSWORD, &[(HOST, PORT)]);
    broker.arm().unwrap();
    let mut waiting = send_connect(address, HOST, PORT, PASSWORD);
    expect_bytes(&mut waiting, ACCEPTED);
    let mut stream = start_tunnel(address, HOST, PORT, PASSWORD);
    expect_closed(&mut stream);
    expect_closed(&mut waiting);
    wait_for("worker panic revocation", || {
        *broker.phase.borrow() == super::Phase::Revoked
    });
    assert!(broker.arm().is_err());
    expect_inactive(address);
    broker.revoke();

    network.assert_events(&[resolved(HOST)]);
    let stats = broker.snapshot();
    assert_eq!(stats.connected, [0]);
    assert!(!stats.complete);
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
    for broker in [&first, &second] {
        wait_for("cross-credential denial count", || {
            broker.snapshot().authority == 1
        });
        assert!(broker.snapshot().diagnostics.denied_by_pair.is_empty());
    }
    expect_rejection(
        first_address,
        OTHER_HOST,
        OTHER_PORT,
        PASSWORD,
        Reject::Authority(OTHER_HOST.into(), OTHER_PORT),
    );
    expect_rejection(
        second_address,
        OTHER_HOST,
        PORT,
        OTHER_PASSWORD,
        Reject::Authority(OTHER_HOST.into(), PORT),
    );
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
        assert_eq!(stats.authority, 2);
        assert_eq!(stats.diagnostics.authentication, 1);
        assert_eq!(stats.diagnostics.not_allowlisted, 1);
        assert_eq!(stats.diagnostics.denied_by_pair.len(), 1);
        assert_eq!(stats.diagnostics.denied_by_pair[0].host, OTHER_HOST);
        assert!(stats.complete);
        assert_eq!(stats.diagnostics.transport_errors, 0);
    }
}

#[test]
fn managed_denials_bound_destinations_and_keep_aggregate_counts() {
    let mut stats = super::Stats::default();
    for port in 1..=17 {
        stats.record(super::Failure::Rejected(Reject::Authority(
            HOST.into(),
            port,
        )));
    }
    stats.record(super::Failure::Rejected(Reject::Authority(HOST.into(), 1)));
    stats.record(super::Failure::Rejected(Reject::Malformed));
    stats.record(super::Failure::Rejected(Reject::Authentication));
    stats.record(super::Failure::Limit(super::ManagedLimit::DnsTimeout));
    assert_eq!(stats.authority, 20);
    assert_eq!(stats.diagnostics.malformed, 1);
    assert_eq!(stats.diagnostics.authentication, 1);
    assert_eq!(stats.diagnostics.denied_by_pair.len(), 16);
    assert_eq!(stats.diagnostics.denied_by_pair[0].count, 2);
    assert_eq!(stats.diagnostics.omitted, 1);
    assert_eq!(
        stats.diagnostics.limits[&super::ManagedLimit::DnsTimeout],
        1
    );
    assert_eq!(stats.diagnostics.transport_errors, 0);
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
    assert_eq!(stats.diagnostics.transport_errors, 0);
}
