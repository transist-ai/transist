// SPDX-License-Identifier: MPL-2.0
//! Wire types for exact offline manual gate decisions. These are not workload signatures.

use crate::GateReviewRequest;
use serde::{Deserialize, Deserializer, Serialize};

/// Schema identifier for an exported authorization request.
pub const GATE_AUTHORIZATION_REQUEST_SCHEMA_V1: &str = "transist.gate_authorization_request.v1";
/// Schema identifier for both layers of a signed decision, also its signing domain.
pub const SIGNED_GATE_DECISION_SCHEMA_V1: &str = "transist.signed_gate_decision.v1";

/// Decision values as stored in gate history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateOutcome {
    /// Continue on the approval path.
    Approved,
    /// Reject the gate.
    Rejected,
    /// Route to a new review iteration.
    RequestChanges,
}

/// One immutable waiting activation. Its digest covers the exported bytes, including whitespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateAuthorizationRequest {
    /// Request schema identifier.
    pub schema: String,
    /// Opaque identifier generated once for this activation.
    pub request_id: String,
    /// Installation audience.
    pub installation_id: String,
    /// Run owning the gate, including for a contained run.
    pub run_id: String,
    /// Pinned workflow identifier.
    pub workflow_id: String,
    /// Exact pinned workflow version.
    pub workflow_version: String,
    /// Recipe-local step identifier.
    pub step_id: String,
    /// Authored gate identifier.
    pub gate_id: String,
    /// Execution number of the initial wait, not of a retry.
    pub execution: u32,
    /// Outcomes the activation permits.
    pub permitted_decisions: Vec<GateOutcome>,
    /// Exact committed document review request, or explicit null for a non-document gate.
    #[serde(deserialize_with = "required_nullable")]
    pub review_request: Option<GateReviewRequest>,
}

fn required_nullable<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<GateReviewRequest>, D::Error> {
    Option::deserialize(deserializer)
}

/// Transport wrapper for the literal signed payload and signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedGateDecision {
    /// Signed decision schema identifier.
    pub schema: String,
    /// Standard base64 of the original UTF-8 payload.
    pub payload: String,
    /// Standard base64 of the raw Ed25519 signature.
    pub signature: String,
}

/// The typed JSON carried by the wrapper. Verification uses its original bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateDecisionPayload {
    /// Same schema identifier as the transport wrapper.
    pub schema: String,
    /// Exactly the exported request ID.
    pub request_id: String,
    /// Lowercase SHA-256 of the original request bytes.
    pub request_sha256: String,
    /// Exactly the request's installation audience.
    pub installation_id: String,
    /// Exactly the request's owning run ID.
    pub run_id: String,
    /// Exactly the request's gate ID.
    pub gate_id: String,
    /// Lowercase SHA-256 of the raw public key.
    pub key_id: String,
    /// The reviewer's chosen permitted outcome.
    pub decision: GateOutcome,
    /// Nonblank reviewer reason.
    pub reason: String,
    /// Claimed signing time in milliseconds; not a trusted timestamp.
    pub signed_at_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_authorization_wire_request_contract() {
        let golden = include_str!("../../../tests/fixtures/gate_authorization/request.json");
        let request: GateAuthorizationRequest = serde_json::from_str(golden).unwrap();
        assert_eq!(
            format!("{}\n", serde_json::to_string(&request).unwrap()),
            golden
        );
        for invalid in [
            golden.replace(",\"review_request\":null", ""),
            golden.replace("\"execution\":1", "\"execution\":1,\"execution\":2"),
            golden.replace("\"execution\":1", "\"execution\":-1"),
            golden.replace("\"approved\"", "\"approve\""),
            golden.replace("\"review_request\"", "\"unknown\""),
        ] {
            assert!(serde_json::from_str::<GateAuthorizationRequest>(&invalid).is_err());
        }
    }
}
