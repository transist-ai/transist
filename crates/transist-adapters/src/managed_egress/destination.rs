// SPDX-License-Identifier: MPL-2.0
//! Resolve an absolute name once and dial only a checked numeric address.

use super::address::is_public;
use hickory_resolver::config::{ResolveHosts, ResolverConfig};
use hickory_resolver::name_server::TokioConnectionProvider;
use hickory_resolver::proto::{ProtoErrorKind, op::ResponseCode, rr::RecordType};
use hickory_resolver::{Name, TokioResolver};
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
    let (system, mut options) = hickory_resolver::system_conf::read_system_conf()
        .map_err(|_| io::Error::other("DNS configuration unavailable"))?;
    let config = ResolverConfig::from_parts(None, vec![], system.name_servers().to_vec());
    options.use_hosts_file = ResolveHosts::Never;
    options.cache_size = 0;
    options.attempts = 1;
    options.num_concurrent_reqs = 1;
    Ok(
        TokioResolver::builder_with_config(config, TokioConnectionProvider::default())
            .with_options(options)
            .build(),
    )
}

async fn answers(
    resolver: &TokioResolver,
    name: Name,
    kind: RecordType,
) -> io::Result<Vec<IpAddr>> {
    match resolver.lookup(name, kind).await {
        Ok(records) => Ok(records
            .iter()
            .filter_map(|record| record.ip_addr())
            .collect()),
        // NODATA is a valid reply for a single-stack destination. NXDOMAIN,
        // timeouts and all other lookup errors invalidate both families.
        Err(error)
            if matches!(
                error.proto().map(|error| error.kind()),
                Some(ProtoErrorKind::NoRecordsFound {
                    response_code: ResponseCode::NoError,
                    ..
                })
            ) =>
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
