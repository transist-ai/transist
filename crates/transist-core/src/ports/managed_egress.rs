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
