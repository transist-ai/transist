// SPDX-License-Identifier: MPL-2.0
use super::destination::{HostNetwork, Network};
use super::tunnel::{Failure, establish};
use super::{connect, hello};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hickory_resolver::proto::rr::Name;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const HOST: &str = "api.example.test";
const PASSWORD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Fake {
    records: Option<Vec<IpAddr>>,
    upstream: Option<SocketAddr>,
    lookups: AtomicUsize,
    dials: Mutex<Vec<SocketAddr>>,
    connects: AtomicUsize,
}

impl Fake {
    fn new(records: Option<&[&str]>) -> Self {
        Self {
            records: records.map(|ips| ips.iter().map(|ip| ip.parse().unwrap()).collect()),
            upstream: None,
            lookups: AtomicUsize::new(0),
            dials: Mutex::default(),
            connects: AtomicUsize::new(0),
        }
    }
}

impl Network for Fake {
    async fn resolve(&self, name: Name) -> io::Result<Vec<IpAddr>> {
        assert_eq!(name.to_ascii(), format!("{HOST}."));
        if self.lookups.fetch_add(1, Ordering::SeqCst) != 0 {
            return Ok(vec!["127.0.0.1".parse().unwrap()]);
        }
        self.records
            .clone()
            .ok_or_else(|| io::Error::other("lookup failed"))
    }

    async fn dial(&self, address: SocketAddr) -> io::Result<TcpStream> {
        self.dials.lock().unwrap().push(address);
        let server = self
            .upstream
            .ok_or_else(|| io::Error::other("dial failed"))?;
        HostNetwork.dial(server).await
    }
}

async fn run(fake: &Fake, password: &str, name: &str) -> Result<TcpStream, Failure> {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(proxy.local_addr().unwrap())
        .await
        .unwrap();
    let (mut socket, _) = proxy.accept().await.unwrap();
    let pairs = [(HOST.to_string(), 8443)];
    let (result, ()) = tokio::join!(
        establish(&mut socket, PASSWORD, &pairs, fake, |index| {
            assert_eq!(index, 0);
            fake.connects.fetch_add(1, Ordering::SeqCst);
        }),
        async {
            let auth = STANDARD.encode(format!("transist:{password}"));
            client.write_all(format!(
                "CONNECT {HOST}:8443 HTTP/1.1\r\nHost: {HOST}:8443\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
            ).as_bytes()).await.unwrap();
            let mut response = [0; 12];
            client.read_exact(&mut response).await.unwrap();
            if password == PASSWORD {
                assert_eq!(&response, b"HTTP/1.1 200");
                let bytes = hello::fixture(name);
                for chunk in bytes.chunks(7) {
                    client.write_all(chunk).await.unwrap();
                    tokio::task::yield_now().await;
                }
            } else {
                assert_eq!(&response, b"HTTP/1.1 407");
            }
        }
    );
    result
}

#[tokio::test]
async fn managed_hello_invalid_credentials_or_wrong_sni_never_resolve() {
    let fake = Fake::new(None);
    assert_eq!(
        run(&fake, "other", HOST).await.unwrap_err(),
        Failure::Rejected(connect::Reject::Authentication)
    );
    assert_eq!(
        run(&fake, PASSWORD, "wrong.example.test")
            .await
            .unwrap_err(),
        Failure::Hello
    );
    assert_eq!(fake.lookups.load(Ordering::SeqCst), 0);
    assert!(fake.dials.lock().unwrap().is_empty());
}

#[tokio::test]
async fn managed_dns_mixed_empty_or_failed_answers_never_dial() {
    for records in [
        None,
        Some(&[][..]),
        Some(&["1.1.1.1", "::1"]),
        Some(&["10.1.2.3", "2606:4700:4700::1111"]),
    ] {
        let fake = Fake::new(records);
        assert_eq!(
            run(&fake, PASSWORD, HOST).await.unwrap_err(),
            Failure::Address
        );
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 1);
        assert!(fake.dials.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn managed_dns_pins_once_and_forwards_only_the_original_hello() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for success in [true, false] {
        let mut fake = Fake::new(Some(&["2606:4700:4700::1111", "1.1.1.1"]));
        if success {
            fake.upstream = Some(server.local_addr().unwrap());
            drop(run(&fake, PASSWORD, HOST).await.unwrap());
            let (mut stream, _) = server.accept().await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            assert_eq!(received, hello::fixture(HOST));
        } else {
            assert_eq!(
                run(&fake, PASSWORD, HOST).await.unwrap_err(),
                Failure::Transport
            );
        }
        assert_eq!(fake.connects.load(Ordering::SeqCst), usize::from(success));
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 1);
        assert_eq!(
            *fake.dials.lock().unwrap(),
            ["[2606:4700:4700::1111]:8443".parse::<SocketAddr>().unwrap()]
        );
    }
}
