// SPDX-License-Identifier: MPL-2.0
//! Pure parsing, context checking and verification for offline gate authorization.
//! This module establishes neither entitlement nor the validity of runtime state.

use anyhow::{Result, anyhow, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use transist_protocol::gate_authorization::{
    GATE_AUTHORIZATION_REQUEST_SCHEMA_V1, GateAuthorizationRequest, GateDecisionPayload,
    GateOutcome, SIGNED_GATE_DECISION_SCHEMA_V1, SignedGateDecision,
};

use crate::trust::sha256_hex;

/// Maximum signed decision file size, including its JSON wrapper.
pub const MAX_SIGNED_DECISION_BYTES: usize = 64 * 1024;
/// Maximum UTF-8 byte length of the decoded reason.
pub const MAX_GATE_REASON_BYTES: usize = 4 * 1024;

/// A grant for exactly one pinned workflow version, gate and outcome.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproverGrant {
    /// Pinned workflow ID.
    pub workflow_id: String,
    /// Pinned workflow version.
    pub workflow_version: String,
    /// Exact authored gate ID.
    pub gate_id: String,
    /// Single permitted outcome.
    pub decision: GateOutcome,
}

impl ApproverGrant {
    /// Compares the exact scope. The caller must separately authenticate the payload.
    pub fn matches(&self, request: &GateAuthorizationRequest, decision: GateOutcome) -> bool {
        self.workflow_id == request.workflow_id
            && self.workflow_version == request.workflow_version
            && self.gate_id == request.gate_id
            && self.decision == decision
    }
}

/// Credential and grant metadata copied while the acceptance lock is held.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizedApprover {
    /// Stable local identity recorded at acceptance.
    pub id: String,
    /// Display label recorded at acceptance.
    pub display: String,
    /// Public credential recorded at acceptance.
    pub key: crate::TrustRootRecord,
    /// Exact grant recorded at acceptance.
    pub grant: ApproverGrant,
}

/// Immutable record of a signed decision accepted by the local runtime.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedGateDecision {
    /// Accepted-decision schema identifier.
    pub schema: String,
    /// Exact request bytes stored as a UTF-8 string.
    pub request: String,
    /// Exact submitted decision file stored as a UTF-8 string.
    pub signed_decision: String,
    /// Runtime-recorded signer and matched grant, not an external attestation.
    pub approver: AuthorizedApprover,
    /// Local acceptance time in Unix milliseconds; not part of the reviewer signature.
    pub accepted_at_ms: u64,
}

/// Local inspection metadata for a verified receipt. This is not a runtime attestation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedGateAuthorization {
    /// Opaque request that the signature authorizes.
    pub request_id: String,
    /// Initial waiting execution for the activation.
    pub execution: u32,
    /// Public credential fingerprint.
    pub key_id: String,
    /// Local display name recorded at acceptance.
    pub display: String,
    /// Current exact grant at the time of acceptance.
    pub grant: ApproverGrant,
}

impl VerifiedGateAuthorization {
    /// Builds local metadata from a receipt and its already verified request.
    pub fn from_receipt(
        receipt: &AcceptedGateDecision,
        request: &GateAuthorizationRequest,
    ) -> Self {
        Self {
            request_id: request.request_id.clone(),
            execution: request.execution,
            key_id: receipt.approver.key.key_id.clone(),
            display: receipt.approver.display.clone(),
            grant: receipt.approver.grant.clone(),
        }
    }
}

impl AcceptedGateDecision {
    /// Schema reserved for a verified, authorized acceptance record.
    pub const SCHEMA: &str = "transist.accepted_gate_decision.v1";

    /// Builds the execution projection from verified evidence. The projection is not a receipt.
    pub fn projection(
        &self,
    ) -> Result<(
        GateAuthorizationRequest,
        transist_protocol::GateDecisionRecord,
    )> {
        let (request, signed) = self.verify()?;
        let signed = signed.payload();
        let decision = match signed.decision {
            GateOutcome::Approved => "approved",
            GateOutcome::Rejected => "rejected",
            GateOutcome::RequestChanges => "request_changes",
        };
        let record = transist_protocol::GateDecisionRecord {
            feedback_wait_id: None,
            schema: "transist.gate_decision.v1".into(),
            run_id: request.run_id.clone(),
            step_id: request.step_id.clone(),
            gate_id: request.gate_id.clone(),
            decision: decision.into(),
            actor: Some(self.approver.id.clone()),
            actor_source: Some("verified_credential".into()),
            reason: Some(signed.reason.clone()),
            decided_at_ms: Some(self.accepted_at_ms),
            review_request: request.review_request.clone(),
        };
        Ok((request, record))
    }

    /// Verifies the included signature, request binding and recorded grant consistency.
    /// This does not independently establish the runtime's historical policy or acceptance time.
    pub fn verify(&self) -> Result<(GateAuthorizationRequest, ParsedGateDecision)> {
        ensure!(self.schema == Self::SCHEMA, "invalid_gate_acceptance");
        let decision = parse_signed_gate_decision(self.signed_decision.as_bytes())?;
        let request = verify_gate_decision_context(&decision, self.request.as_bytes())?;
        let key = decode_gate_public_key(&self.approver.key)?;
        verify_gate_decision_signature(&decision, &key)?;
        ensure!(
            self.approver
                .grant
                .matches(&request, decision.payload().decision),
            "invalid_gate_acceptance_grant"
        );
        Ok((request, decision))
    }
}

/// Parsed signed decision with its original payload bytes preserved.
pub struct ParsedGateDecision {
    payload: GateDecisionPayload,
    payload_bytes: Vec<u8>,
    signature: Signature,
}

impl ParsedGateDecision {
    /// Returns the parsed decision. Its contents are untrusted until verified.
    pub fn payload(&self) -> &GateDecisionPayload {
        &self.payload
    }

    /// Returns the exact decoded payload bytes.
    pub fn payload_bytes(&self) -> &[u8] {
        &self.payload_bytes
    }

    /// Returns the raw signature bytes.
    pub fn signature_bytes(&self) -> [u8; 64] {
        self.signature.to_bytes()
    }
}

/// Returns the SHA-256 of the original request bytes, never of a re-serialization.
pub fn gate_authorization_request_digest(raw: &[u8]) -> String {
    sha256_hex(raw)
}

fn opaque_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn lowercase_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// Parses the exported request and rejects malformed or inconsistent review context.
pub fn parse_gate_authorization_request(raw: &[u8]) -> Result<GateAuthorizationRequest> {
    let request: GateAuthorizationRequest =
        serde_json::from_slice(raw).map_err(|_| anyhow!("malformed_gate_request"))?;
    ensure!(
        request.schema == GATE_AUTHORIZATION_REQUEST_SCHEMA_V1
            && opaque_id(&request.request_id)
            && !request.installation_id.trim().is_empty()
            && !request.run_id.trim().is_empty()
            && !request.workflow_id.trim().is_empty()
            && !request.workflow_version.trim().is_empty()
            && !request.step_id.trim().is_empty()
            && !request.gate_id.trim().is_empty()
            && request.execution > 0
            && !request.permitted_decisions.is_empty()
            && request
                .permitted_decisions
                .iter()
                .enumerate()
                .all(|(i, value)| { !request.permitted_decisions[..i].contains(value) }),
        "malformed_gate_request"
    );
    if let Some(review) = &request.review_request {
        ensure!(
            review.schema == "transist.gate_review_request.v1"
                && review.run_id == request.run_id
                && review.gate_id == request.gate_id
                && review.step_id == request.step_id
                && review.execution == request.execution
                && !review.review_documents.is_empty()
                && review.review_documents.iter().all(|revision| {
                    revision.schema == transist_protocol::DocumentRevision::SCHEMA
                }),
            "malformed_review_context"
        );
    }
    Ok(request)
}

/// Parses a bounded signed decision, without authorizing it or exposing its contents in errors.
pub fn parse_signed_gate_decision(raw: &[u8]) -> Result<ParsedGateDecision> {
    ensure!(
        raw.len() <= MAX_SIGNED_DECISION_BYTES,
        "gate_decision_too_large"
    );
    let envelope: SignedGateDecision =
        serde_json::from_slice(raw).map_err(|_| anyhow!("malformed_gate_decision"))?;
    ensure!(
        envelope.schema == SIGNED_GATE_DECISION_SCHEMA_V1,
        "malformed_gate_decision"
    );
    let payload_bytes = STANDARD
        .decode(envelope.payload)
        .map_err(|_| anyhow!("malformed_gate_decision"))?;
    let signature = STANDARD
        .decode(envelope.signature)
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or_else(|| anyhow!("malformed_gate_decision"))?;
    let payload: GateDecisionPayload =
        serde_json::from_slice(&payload_bytes).map_err(|_| anyhow!("malformed_gate_decision"))?;
    ensure!(
        payload.schema == envelope.schema
            && opaque_id(&payload.request_id)
            && lowercase_sha256(&payload.request_sha256)
            && lowercase_sha256(&payload.key_id)
            && !payload.installation_id.trim().is_empty()
            && !payload.run_id.trim().is_empty()
            && !payload.gate_id.trim().is_empty()
            && payload.reason.len() <= MAX_GATE_REASON_BYTES
            && !payload.reason.trim().is_empty(),
        "malformed_gate_decision"
    );
    Ok(ParsedGateDecision {
        payload,
        payload_bytes,
        signature,
    })
}

/// Makes the exact domain-separated message for verification or an external signer.
pub fn gate_decision_signing_message(payload_bytes: &[u8]) -> Vec<u8> {
    [
        SIGNED_GATE_DECISION_SCHEMA_V1.as_bytes(),
        b"\0",
        payload_bytes,
    ]
    .concat()
}

/// Decodes and validates an admin public-key export for gate use. Errors omit file contents.
pub fn parse_gate_public_key(raw: &[u8]) -> Result<(crate::TrustRootRecord, [u8; 32])> {
    let record = std::str::from_utf8(raw)
        .ok()
        .and_then(|text| crate::parse_trust_root(text).ok())
        .ok_or_else(|| anyhow!("invalid_gate_public_key_file"))?;
    let bytes = decode_gate_public_key(&record)?;
    Ok((record, bytes))
}

/// Validates the fingerprint and raw public key in a gate credential export.
pub fn decode_gate_public_key(record: &crate::TrustRootRecord) -> Result<[u8; 32]> {
    let bytes = STANDARD
        .decode(&record.public_key)
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .ok_or_else(|| anyhow!("invalid_gate_key"))?;
    ensure!(
        record.schema == crate::TRUST_ROOT_SCHEMA_V1
            && !record.name.trim().is_empty()
            && sha256_hex(&bytes) == record.key_id,
        "invalid_gate_key"
    );
    gate_verifying_key(&bytes)?;
    Ok(bytes)
}

fn gate_verifying_key(raw: &[u8; 32]) -> Result<VerifyingKey> {
    let key = VerifyingKey::from_bytes(raw).map_err(|_| anyhow!("invalid_gate_key"))?;
    ensure!(
        key.to_edwards().compress().to_bytes() == *raw && !key.is_weak(),
        "invalid_gate_key"
    );
    Ok(key)
}

/// Checks Ed25519 and the key fingerprint. This does not check registry trust or grant scope.
pub fn verify_gate_decision_signature(
    decision: &ParsedGateDecision,
    public_key: &[u8; 32],
) -> Result<()> {
    ensure!(
        sha256_hex(public_key) == decision.payload.key_id,
        "gate_key_mismatch"
    );
    let key = gate_verifying_key(public_key)?;
    key.verify_strict(
        &gate_decision_signing_message(decision.payload_bytes()),
        &decision.signature,
    )
    .map_err(|_| anyhow!("invalid_gate_signature"))
}

/// Compares a parsed decision to the exact exported request bytes and returns the bound context.
/// Callers must also verify the signature and, for acceptance, check the current grant and wait.
pub fn verify_gate_decision_context(
    decision: &ParsedGateDecision,
    request_bytes: &[u8],
) -> Result<GateAuthorizationRequest> {
    let request = parse_gate_authorization_request(request_bytes)?;
    let payload = decision.payload();
    ensure!(
        payload.request_id == request.request_id
            && payload.installation_id == request.installation_id
            && payload.run_id == request.run_id
            && payload.gate_id == request.gate_id
            && payload.request_sha256 == gate_authorization_request_digest(request_bytes)
            && request.permitted_decisions.contains(&payload.decision),
        "gate_request_mismatch"
    );
    Ok(request)
}

#[cfg(test)]
#[path = "gate_authorization_tests.rs"]
mod tests;
