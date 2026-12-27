// SPDX-License-Identifier: MPL-2.0
//! Resolve an absolute name once and dial only a checked numeric address.

use super::address::is_public;
use hickory_resolver::TokioResolver;
use hickory_resolver::config::{ResolveHosts, ResolverConfig};
use hickory_resolver::net::{DnsError, NetError, runtime::TokioRuntimeProvider};
use hickory_resolver::proto::{
    op::ResponseCode,
    rr::{Name, RecordType},
};
use std::io;
use std::net::{IpAddr, SocketAddr};
use tokio::net::TcpStream;

/// Private seam for deterministic tests. Production always uses the host resolver.
pub(super) trait Network: Send + Sync + 'static {
    /// Return all A and AAAA answers, or fail the whole lookup.
    fn resolve(&self, name: Name) -> impl Future<Output = io::Result<Vec<IpAddr>>> + Send;

    /// Make a single connection without a hostname or a proxy.
    fn dial(&self, address: SocketAddr) -> impl Future<Output = io::Result<TcpStream>> + Send;
}

pub(super) struct HostNetwork;

impl Network for HostNetwork {
    async fn resolve(&self, name: Name) -> io::Result<Vec<IpAddr>> {
        let resolver = resolver()?;
        // A combined lookup can discard one family's error when the other succeeds.
        let (mut addresses, v6) = tokio::try_join!(
            answers(&resolver, name.clone(), RecordType::A),
            answers(&resolver, name, RecordType::AAAA)
        )?;
        addresses.extend(v6);
        // A public address assigned to this host is still a local destination.
        #[cfg(unix)]
        for interface in nix::ifaddrs::getifaddrs()? {
            if let Some(address) = interface.address {
                let local = address
                    .as_sockaddr_in()
                    .map(|addr| IpAddr::V4(addr.ip()))
                    .or_else(|| address.as_sockaddr_in6().map(|addr| IpAddr::V6(addr.ip())));
                if local.is_some_and(|ip| addresses.contains(&ip)) {
                    return Err(io::Error::other("local interface address"));
                }
            }
        }
        Ok(addresses)
    }

    async fn dial(&self, address: SocketAddr) -> io::Result<TcpStream> {
        TcpStream::connect(address).await
    }
}

fn resolver() -> io::Result<TokioResolver> {
    let (system, options) = hickory_resolver::system_conf::read_system_conf()
        .map_err(|_| io::Error::other("DNS configuration unavailable"))?;
    resolver_for(system, options)
}

fn resolver_for(
    system: ResolverConfig,
    mut options: hickory_resolver::config::ResolverOpts,
) -> io::Result<TokioResolver> {
    let config = ResolverConfig::from_parts(None, vec![], system.name_servers().to_vec());
    options.use_hosts_file = ResolveHosts::Never;
    options.cache_size = 0;
    options.attempts = 1;
    options.num_concurrent_reqs = 1;
    // Check the whole answer set in pin(), including mixed public/private answers.
    options.deny_answers.clear();
    TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
        .with_options(options)
        .build()
        .map_err(|_| io::Error::other("DNS resolver unavailable"))
}

async fn answers(
    resolver: &TokioResolver,
    name: Name,
    kind: RecordType,
) -> io::Result<Vec<IpAddr>> {
    match resolver.lookup(name, kind).await {
        Ok(records) => Ok(records
            .answers()
            .iter()
            .filter_map(|record| record.data.ip_addr())
            .collect()),
        // NODATA is a valid reply for a single-stack destination. NXDOMAIN,
        // timeouts and all other lookup errors invalidate both families.
        Err(NetError::Dns(DnsError::NoRecordsFound(details)))
            if details.response_code == ResponseCode::NoError =>
        {
            Ok(Vec::new())
        }
        Err(_) => Err(io::Error::other("DNS lookup failed")),
    }
}

/// Reject an empty or mixed answer before selecting the first address.
pub(super) async fn pin(network: &impl Network, host: &str, port: u16) -> Result<SocketAddr, ()> {
    let name = Name::from_ascii(format!("{host}.")).map_err(|_| ())?;
    let records = network.resolve(name).await.map_err(|_| ())?;
    if records.iter().any(|ip| !is_public(*ip)) {
        return Err(());
    }
    Ok(SocketAddr::new(*records.first().ok_or(())?, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::config::{NameServerConfig, ResolverOpts};
    use hickory_resolver::proto::{
        op::Message,
        rr::{RData, Record, rdata::A},
    };
    use std::time::Duration;
    use tokio::net::UdpSocket;

    #[tokio::test]
    async fn managed_dns_resolver_keeps_mixed_answers_and_distinguishes_nodata() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let endpoint = socket.local_addr().unwrap();
        let mut server = NameServerConfig::udp(endpoint.ip());
        server.connections[0].port = endpoint.port();
        let config = ResolverConfig::from_parts(None, vec![], vec![server]);
        let resolver = resolver_for(config, ResolverOpts::default()).unwrap();
        let name = Name::from_ascii("api.example.com.").unwrap();
        for (kind, code) in [
            (RecordType::A, ResponseCode::NoError),
            (RecordType::AAAA, ResponseCode::NoError),
            (RecordType::AAAA, ResponseCode::NXDomain),
        ] {
            let reply = async {
                let mut buf = [0; 1024];
                let (size, peer) = socket.recv_from(&mut buf).await.unwrap();
                let query = Message::from_vec(&buf[..size]).unwrap();
                assert_eq!(query.queries[0].name, name);
                assert_eq!(query.queries[0].query_type, kind);
                let mut reply = Message::response(query.metadata.id, query.metadata.op_code);
                reply.queries = query.queries;
                reply.metadata.recursion_available = true;
                reply.metadata.response_code = code;
                if kind == RecordType::A {
                    for ip in [A::new(93, 184, 216, 34), A::new(10, 0, 0, 1)] {
                        reply.add_answer(Record::from_rdata(name.clone(), 60, RData::A(ip)));
                    }
                }
                socket
                    .send_to(&reply.to_vec().unwrap(), peer)
                    .await
                    .unwrap();
            };
            let lookup = answers(&resolver, name.clone(), kind);
            let (records, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(lookup, reply)
            })
            .await
            .unwrap();
            if code == ResponseCode::NXDomain {
                assert!(records.is_err());
            } else if kind == RecordType::AAAA {
                assert!(records.unwrap().is_empty());
            } else {
                let records = records.unwrap();
                assert_eq!(records.len(), 2);
                assert!(records.contains(&IpAddr::from([93, 184, 216, 34])));
                assert!(records.contains(&IpAddr::from([10, 0, 0, 1])));
            }
        }
    }
}
