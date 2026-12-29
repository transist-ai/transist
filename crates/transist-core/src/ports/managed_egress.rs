// SPDX-License-Identifier: MPL-2.0
//! One-use managed execution authority and host-owned evidence.

use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use transist_protocol::{AdapterKind, ExecutionRequest, ExecutionResult, NetworkPolicy};

/// Authority for a single approved invocation. It cannot be cloned, logged,
/// serialized, or constructed by an adapter from a saved request.
pub struct ManagedEgressPermit {
    invoke_id: String,
    adapter: AdapterKind,
    pairs: Vec<(String, u16)>,
    password: String,
    proxy: Arc<OnceLock<String>>,
}

impl ManagedEgressPermit {
    pub(crate) fn mint(
        request: &ExecutionRequest,
        pairs: Vec<(String, u16)>,
        proxy: Arc<OnceLock<String>>,
    ) -> anyhow::Result<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("managed credential unavailable"))?;
        Ok(Self {
            invoke_id: request.invoke_id.clone(),
            adapter: request.adapter_kind,
            pairs,
            password: hex::encode(bytes),
            proxy,
        })
    }

    /// Return the exact attempt ID selected by the kernel.
    pub fn invoke_id(&self) -> &str {
        &self.invoke_id
    }

    /// Return the adapter allowed to consume this permit.
    pub fn adapter(&self) -> AdapterKind {
        self.adapter
    }

    /// Return the approved destinations in evidence order.
    pub fn pairs(&self) -> &[(String, u16)] {
        &self.pairs
    }

    /// Borrow the transient broker password for child setup and authentication.
    pub fn password(&self) -> &str {
        &self.password
    }

    /// Register the first listener URL for redaction and return it for child setup.
    pub fn proxy_url(&self, port: u16) -> String {
        self.proxy
            .get_or_init(|| format!("http://transist:{}@127.0.0.1:{port}", self.password))
            .clone()
    }

    /// Check the invocation identity and exact policy before consuming authority.
    pub fn matches(&self, request: &ExecutionRequest) -> bool {
        request.invoke_id == self.invoke_id
            && request.adapter_kind == self.adapter
            && request.policy["network"]["source"] == "step"
            && serde_json::from_value::<NetworkPolicy>(request.policy["network"].clone())
                .is_ok_and(|policy| !self.pairs.is_empty() && policy.managed_pairs() == self.pairs)
    }
}

/// Native isolation boundary used for an attempt.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedBackend {
    /// macOS sandbox-exec with an exact TCP exception.
    SandboxExec,
    /// Linux Bubblewrap with a private network namespace.
    Bwrap,
}

/// Observed upstream TCP connections for one approved destination.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedPairCount {
    /// Approved DNS name.
    pub host: String,
    /// Explicit TCP port.
    pub port: u16,
    /// Successful TCP connects, regardless of later TLS failure.
    pub connections: u64,
}

/// Denial counts, without client-supplied names, addresses or headers.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedDenials {
    /// Malformed, unauthenticated or unauthorized requests.
    pub authority: u64,
    /// Rejected ClientHello records.
    pub hello: u64,
    /// Failed destination checks.
    pub address: u64,
    /// Time or concurrency limits.
    pub limit: u64,
}

/// Phase where a broker resource limit was reached.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedLimit {
    /// No worker available at accept.
    Capacity,
    /// CONNECT request timed out.
    RequestTimeout,
    /// TLS ClientHello timed out.
    HelloTimeout,
    /// Name resolution timed out.
    DnsTimeout,
    /// Upstream TCP connect timed out.
    ConnectTimeout,
    /// Forwarding the initial ClientHello timed out.
    WriteTimeout,
    /// Established tunnel timed out.
    RelayTimeout,
}

/// Authenticated CONNECT target outside the approved pairs. Never grants authority.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedDeniedPair {
    /// Validated DNS name.
    pub host: String,
    /// Requested TCP port.
    pub port: u16,
    /// Number of rejections for this pair.
    pub count: u64,
}

/// Per-attempt breakdown of the authority and limit counters.
#[derive(Default, Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedDiagnostics {
    /// Invalid CONNECT requests. Their contents are discarded.
    pub malformed: u64,
    /// Requests without valid credentials.
    pub authentication: u64,
    /// Authenticated requests outside the allowlist, including omitted pairs.
    pub not_allowlisted: u64,
    /// Bounded, sorted sample of distinct rejected destinations.
    pub denied_by_pair: Vec<ManagedDeniedPair>,
    /// Rejections omitted due to redaction or the sample bound.
    pub omitted: u64,
    /// Connection I/O errors, separate from policy denials and timeouts.
    #[serde(default)]
    pub transport_errors: u64,
    /// Counts for observed resource limits only.
    pub limits: std::collections::BTreeMap<ManagedLimit, u64>,
}

impl ManagedDiagnostics {
    /// Maximum number of distinct rejected destinations retained per attempt.
    pub const MAX_PAIRS: usize = 16;

    /// Count a validated, authenticated rejection without retaining request headers.
    pub fn record_denial(&mut self, host: String, port: u16) {
        self.not_allowlisted += 1;
        match self
            .denied_by_pair
            .binary_search_by(|p| (&p.host, p.port).cmp(&(&host, port)))
        {
            Ok(i) => self.denied_by_pair[i].count += 1,
            Err(i) if self.denied_by_pair.len() < Self::MAX_PAIRS => {
                self.denied_by_pair.insert(
                    i,
                    ManagedDeniedPair {
                        host,
                        port,
                        count: 1,
                    },
                );
            }
            Err(_) => self.omitted += 1,
        }
    }

    /// Check host observations against the pinned destinations and aggregate counters.
    pub fn valid_for(&self, approved: &[(String, u16)], totals: ManagedDenials) -> bool {
        self.denied_by_pair.len() <= Self::MAX_PAIRS
            && self
                .denied_by_pair
                .windows(2)
                .all(|w| (&w[0].host, w[0].port) < (&w[1].host, w[1].port))
            && self.denied_by_pair.iter().all(|p| {
                p.count > 0
                    && p.port != 0
                    && transist_protocol::network_policy::is_managed_dns_name(&p.host)
                    && !approved
                        .iter()
                        .any(|(host, port)| host == &p.host && *port == p.port)
            })
            && self
                .denied_by_pair
                .iter()
                .try_fold(self.omitted, |n, p| n.checked_add(p.count))
                == Some(self.not_allowlisted)
            && self
                .malformed
                .checked_add(self.authentication)
                .and_then(|n| n.checked_add(self.not_allowlisted))
                == Some(totals.authority)
            && self
                .limits
                .values()
                .copied()
                .try_fold(0u64, u64::checked_add)
                == Some(totals.limit)
    }
}

/// Trusted host counters scoped to one invocation.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedEgressEvidence {
    /// Selected native sandbox.
    pub backend: ManagedBackend,
    /// All approved destinations, including those with zero connections.
    pub connected_by_pair: Vec<ManagedPairCount>,
    /// Broker denials by stage.
    pub denied_by_reason: ManagedDenials,
    /// Absent for older evidence that recorded aggregate counts only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<ManagedDiagnostics>,
    /// False if the host could not account for the whole attempt.
    pub complete: bool,
}

/// The plugin result and the broker's independent observations.
pub struct ManagedExecutionResult {
    /// Normalized adapter result.
    pub result: ExecutionResult,
    /// Observations supplied by the host, never by plugin output.
    pub evidence: ManagedEgressEvidence,
}
