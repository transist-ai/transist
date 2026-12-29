// SPDX-License-Identifier: MPL-2.0
//! Real TLS endpoints with a private DNS/dial seam and no external network.

use super::*;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::UdpSocket;

const PUBLIC: [u8; 4] = [93, 184, 216, 34];
const PAYLOAD: &[u8] = b"one reviewed payload";

#[derive(Clone)]
struct LocalNetwork {
    address: SocketAddr,
    lookups: Arc<AtomicUsize>,
    dials: Arc<AtomicUsize>,
}

impl Network for LocalNetwork {
    async fn resolve(&self, name: hickory_resolver::proto::rr::Name) -> io::Result<Vec<IpAddr>> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        assert_eq!(name.to_ascii(), format!("{HOST}."));
        Ok(vec![IpAddr::from(PUBLIC)])
    }

    async fn dial(&self, address: SocketAddr) -> io::Result<tokio::net::TcpStream> {
        self.dials.fetch_add(1, Ordering::SeqCst);
        assert_eq!(address, SocketAddr::from((PUBLIC, 443)));
        tokio::net::TcpStream::connect(self.address).await
    }
}

fn server(name: &str) -> (String, ServerConfig) {
    let mut ca = CertificateParams::default();
    ca.distinguished_name.push(DnType::CommonName, "Fixture CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let signing_key = KeyPair::generate().unwrap();
    let root = ca.self_signed(&signing_key).unwrap();
    let issuer = Issuer::new(ca, signing_key);
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec![name.to_string()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let server =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
    (root.pem(), server)
}

fn serve(listener: TcpListener, config: ServerConfig, case: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    listener.set_nonblocking(true).unwrap();
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("missing local TLS connection: {error}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut tls = ServerConnection::new(Arc::new(config)).unwrap();
    if case == "invalid" {
        let mut peer = &socket;
        while tls.is_handshaking() {
            if tls.complete_io(&mut peer).is_err() {
                return;
            }
        }
        panic!("TLS accepted a certificate for another name");
    }
    let mut stream = BufReader::new(StreamOwned::new(tls, socket));
    let mut request = String::new();
    stream.read_line(&mut request).unwrap();
    assert_eq!(request, format!("POST /{case} HTTP/1.1\r\n"));
    let mut length = None;
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        assert!(!line.is_empty() && !line.to_lowercase().contains("proxy-authorization"));
        if let Some(size) = line.strip_prefix("Content-Length: ") {
            length = Some(size.trim().parse::<usize>().unwrap());
        }
    }
    assert_eq!(length, Some(PAYLOAD.len()));
    let mut body = vec![0; PAYLOAD.len()];
    stream.read_exact(&mut body).unwrap();
    assert_eq!(body, PAYLOAD);
    let response = if case == "redirect" {
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://blocked.example.test/second\r\nContent-Length: 0\r\n\r\n"
    } else {
        "HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\naccepted"
    };
    stream.get_mut().write_all(response.as_bytes()).unwrap();
    stream.get_mut().flush().unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn network_assurance_managed_process_and_mcp() {
    #[cfg(target_os = "linux")]
    let _launcher = crate::filesystem_sandbox::managed_test_launcher();
    let direct = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = direct.local_addr().unwrap();
    let udp = UdpSocket::bind(endpoint).unwrap();
    let _control = TcpStream::connect(endpoint).unwrap();
    direct.accept().unwrap();
    direct.set_nonblocking(true).unwrap();
    udp.set_nonblocking(true).unwrap();
    for kind in FIXTURE_ADAPTERS {
        for case in ["allowed", "invalid", "redirect"] {
            let mut fixture = Fixture::new(kind, "tls", endpoint.port());
            let name = if case == "invalid" {
                "wrong.example.test"
            } else {
                HOST
            };
            let (ca, config) = server(name);
            fs::write(fixture.workspace.join("ca.pem"), ca).unwrap();
            fs::write(fixture.workspace.join("request"), PAYLOAD).unwrap();
            fixture.invocation.request.input = json!({"value":case});
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let network = LocalNetwork {
                address: listener.local_addr().unwrap(),
                lookups: Arc::default(),
                dials: Arc::default(),
            };
            let server = thread::spawn(move || serve(listener, config, case));
            let observation = fixture.execute(network.clone());
            let result = observation.result;
            assert_eq!(
                network.lookups.load(Ordering::SeqCst),
                1,
                "{kind}/{case}: {result:?}"
            );
            assert_eq!(network.dials.load(Ordering::SeqCst), 1);
            server.join().unwrap();
            let evidence = observation.evidence;
            assert!(evidence.complete);
            assert_eq!(
                evidence.backend,
                if cfg!(target_os = "macos") {
                    ManagedBackend::SandboxExec
                } else {
                    ManagedBackend::Bwrap
                }
            );
            assert_eq!(evidence.connected_by_pair.len(), 1);
            assert_eq!(evidence.connected_by_pair[0].connections, 1);
            assert_eq!(
                evidence.denied_by_reason.authority,
                u64::from(case == "redirect")
            );
            if case == "redirect" {
                let details = evidence.diagnostics.unwrap();
                assert_eq!(details.not_allowlisted, 1);
                assert_eq!(details.denied_by_pair.len(), 1);
                assert_eq!(details.denied_by_pair[0].host, "blocked.example.test");
                assert_eq!(details.denied_by_pair[0].port, 443);
                assert_eq!(result.status, "failed");
                assert_eq!(
                    result.error.as_ref().map(|error| error.code),
                    Some(CanonicalErrorCode::ToolExecutionError),
                    "{result:?}"
                );
            } else {
                assert_eq!(result.status, "success", "{kind}/{case}: {result:?}");
                assert_eq!(
                    result.output["outcome"],
                    if case == "allowed" {
                        "delivered"
                    } else {
                        "invalid"
                    }
                );
            }
            let response = fixture.workspace.join("response");
            if case == "allowed" {
                assert_eq!(fs::read(response).unwrap(), b"accepted");
            } else {
                assert!(!response.exists());
            }
            assert_eq!(
                direct.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(
                udp.recv(&mut [0]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
    }
}
