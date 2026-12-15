// SPDX-License-Identifier: MPL-2.0
//! Offline manual gate signing.

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::Signer;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use transist_core::gate_authorization::{
    MAX_GATE_REASON_BYTES, gate_authorization_request_digest, gate_decision_signing_message,
    parse_gate_authorization_request, parse_signed_gate_decision,
};
use transist_protocol::gate_authorization::{
    GateDecisionPayload, GateOutcome, SIGNED_GATE_DECISION_SCHEMA_V1 as SCHEMA, SignedGateDecision,
};

const MAX_REQUEST_BYTES: u64 = 4 * 1024 * 1024;

/// Checks evidence without consulting any runtime or claiming independent trust in its policy.
pub fn verify_gate_evidence(
    evidence: &Path,
    public_key: Option<&Path>,
) -> Result<serde_json::Value> {
    use transist_core::gate_authorization::{
        AcceptedGateDecision, decode_gate_public_key, verify_gate_decision_signature,
    };
    let mut raw = Vec::new();
    let cap = MAX_REQUEST_BYTES * 3;
    File::open(evidence)?.take(cap + 1).read_to_end(&mut raw)?;
    ensure!(raw.len() as u64 <= cap, "gate evidence exceeds size limit");
    let accepted: AcceptedGateDecision =
        serde_json::from_slice(&raw).map_err(|_| anyhow::anyhow!("insufficient gate evidence"))?;
    let (request, parsed) = accepted.verify()?;
    let key_match = if let Some(path) = public_key {
        let root = crate::signature::load_trust_root(path)?;
        verify_gate_decision_signature(&parsed, &decode_gate_public_key(&root)?)?;
        "matched"
    } else {
        "unknown"
    };
    Ok(serde_json::json!({
        "signature": "verified", "independent_key_match": key_match,
        "runtime_recorded_grant": accepted.approver.grant,
        "runtime_recorded_acceptance_time_ms": accepted.accepted_at_ms,
        "request_id": request.request_id, "run_id": request.run_id,
        "installation_id": request.installation_id, "gate_id": request.gate_id,
        "decision": parsed.payload().decision, "reason": parsed.payload().reason,
    }))
}

/// Reviews a gate request with the operator and writes a signed file only after explicit confirmation.
pub fn sign_gate_decision(
    request_path: &Path,
    expected_sha256: &str,
    private_key_file: &Path,
    decision: GateOutcome,
    reason: &str,
    output: &Path,
) -> Result<()> {
    ensure!(
        !reason.trim().is_empty() && reason.len() <= MAX_GATE_REASON_BYTES,
        "reason must be nonblank and at most 4096 UTF-8 bytes"
    );
    let mut raw = Vec::new();
    File::open(request_path)?
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut raw)?;
    ensure!(
        raw.len() as u64 <= MAX_REQUEST_BYTES,
        "gate request exceeds size limit"
    );
    let digest = gate_authorization_request_digest(&raw);
    ensure!(
        digest == expected_sha256,
        "gate request does not match the independently supplied SHA-256"
    );
    let request = parse_gate_authorization_request(&raw)?;
    ensure!(
        decision != GateOutcome::RequestChanges,
        "sign-off accepts only approved or rejected"
    );
    ensure!(
        request.permitted_decisions.contains(&decision),
        "decision is not permitted by this request"
    );
    {
        let mut stderr = io::stderr().lock();
        writeln!(
            stderr,
            "Workflow: {:?}@{:?}\nRun: {:?}\nStep: {:?}\nGate: {:?}\nInitial wait: {}\nInstallation: {:?}\nRequest: {:?}\nSHA-256: {}\nDecision: {}\nReason: {:?}",
            request.workflow_id,
            request.workflow_version,
            request.run_id,
            request.step_id,
            request.gate_id,
            request.execution,
            request.installation_id,
            request.request_id,
            digest,
            serde_json::to_string(&decision)?,
            reason
        )?;
        if let Some(review) = &request.review_request {
            for revision in &review.review_documents {
                writeln!(
                    stderr,
                    "Document {:?}: revision {:?}, SHA-256 {:?}",
                    revision.document, revision.revision_id, revision.blob.sha256
                )?;
            }
        }
        writeln!(stderr, "Confirm the exact decision by typing 'sign':")?;
        stderr.flush()?;
    }
    let mut confirmation = String::new();
    io::stdin().read_line(&mut confirmation)?;
    ensure!(confirmation.trim() == "sign", "gate signing canceled");
    let key = crate::signature::load_admin_key(private_key_file)
        .map_err(|_| anyhow::anyhow!("failed to load a valid private admin key"))?;
    let payload = serde_json::to_vec(&GateDecisionPayload {
        schema: SCHEMA.into(),
        request_id: request.request_id,
        request_sha256: digest,
        installation_id: request.installation_id,
        run_id: request.run_id,
        gate_id: request.gate_id,
        key_id: key.record.key_id,
        decision,
        reason: reason.into(),
        signed_at_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?,
    })?;
    let signature = key
        .signing_key
        .sign(&gate_decision_signing_message(&payload));
    let bytes = serde_json::to_vec(&SignedGateDecision {
        schema: SCHEMA.into(),
        payload: STANDARD.encode(payload),
        signature: STANDARD.encode(signature.to_bytes()),
    })?;
    parse_signed_gate_decision(&bytes)?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(output)
        .context("failed publishing signed gate decision")?;
    Ok(())
}
