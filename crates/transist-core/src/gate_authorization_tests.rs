// SPDX-License-Identifier: MPL-2.0
use super::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};

const REQUEST: &str = include_str!("../../../tests/fixtures/gate_authorization/request.json");
const DECISION: &str = include_str!("../../../tests/fixtures/gate_authorization/decision.json");
const PUBLIC_KEY: &str = include_str!("../../../tests/fixtures/gate_authorization/public-key.b64");

fn vector() -> ParsedGateDecision {
    parse_signed_gate_decision(DECISION.as_bytes()).unwrap()
}

fn public_key() -> [u8; 32] {
    STANDARD
        .decode(PUBLIC_KEY.trim_end())
        .unwrap()
        .try_into()
        .unwrap()
}

fn envelope(payload: &[u8], signature: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&SignedGateDecision {
        schema: SIGNED_GATE_DECISION_SCHEMA_V1.into(),
        payload: STANDARD.encode(payload),
        signature: STANDARD.encode(signature),
    })
    .unwrap()
}

#[test]
fn gate_authorization_wire_independent_public_vector() {
    // Generated with Swift CryptoKit using an ephemeral key; only public material was saved.
    let decision = vector();
    assert_eq!(
        gate_authorization_request_digest(REQUEST.as_bytes()),
        "d8a7834b7fac4ce0c4f83af62e7fce675eef4c581636f5c756faf5be0677ec65"
    );
    assert_eq!(decision.payload().reason, "Reviewed café");
    verify_gate_decision_signature(&decision, &public_key()).unwrap();
    verify_gate_decision_context(&decision, REQUEST.as_bytes()).unwrap();
    assert!(verify_gate_decision_signature(&decision, &[0; 32]).is_err());
    assert!(verify_gate_decision_context(&decision, REQUEST.trim_end().as_bytes()).is_err());
}

#[test]
fn gate_authorization_wire_each_request_field_is_bound() {
    let decision = vector();
    for (field, replacement) in [
        ("request_id", json!("req-02")),
        ("installation_id", json!("home-02")),
        ("run_id", json!("run-02")),
        ("workflow_id", json!("other")),
        ("workflow_version", json!("0.1.1")),
        ("step_id", json!("other")),
        ("gate_id", json!("other")),
        ("execution", json!(2)),
        ("permitted_decisions", json!(["approved"])),
        (
            "review_request",
            json!({
                "schema":"transist.gate_review_request.v1", "run_id":"run-01", "gate_id":"approval",
                "step_id":"review", "execution":1, "review_documents":[{
                    "schema":"transist.document_revision.v1", "revision_id":"revision-1",
                    "root_run_id":"run-01", "document":"notes", "run_id":"run-01", "step_id":"write",
                    "execution":1, "commit_sequence":1, "kind":"file",
                    "blob":{"sha256":"00".repeat(32),"size_bytes":0}, "size_bytes":0,"file_count":1
                }]
            }),
        ),
    ] {
        let mut changed: Value = serde_json::from_str(REQUEST).unwrap();
        // Keep the original field order and whitespace so the change is isolated.
        let old_token = format!("\"{field}\":{}", changed[field]);
        changed[field] = replacement;
        let raw = REQUEST.replacen(&old_token, &format!("\"{field}\":{}", changed[field]), 1);
        assert_ne!(raw, REQUEST, "{field}");
        parse_gate_authorization_request(raw.as_bytes()).unwrap();
        assert!(
            verify_gate_decision_context(&decision, raw.as_bytes()).is_err(),
            "{field}"
        );
    }
}

#[test]
fn gate_authorization_wire_preserves_signed_bytes_and_rejects_workload_signatures() {
    let key = SigningKey::from_bytes(&[129; 32]);
    let public = key.verifying_key().to_bytes();
    let mut payload = vector().payload().clone();
    payload.key_id = sha256_hex(&public);
    let bytes = serde_json::to_vec_pretty(&payload).unwrap();
    let signed = key.sign(&[b"transist.signed_gate_decision.v1\0".as_slice(), &bytes].concat());
    let parsed = parse_signed_gate_decision(&envelope(&bytes, &signed.to_bytes())).unwrap();
    assert_eq!(parsed.payload_bytes(), bytes);
    verify_gate_decision_signature(&parsed, &public).unwrap();
    let compact = serde_json::to_vec(&payload).unwrap();
    let parsed = parse_signed_gate_decision(&envelope(&compact, &signed.to_bytes())).unwrap();
    assert!(verify_gate_decision_signature(&parsed, &public).is_err());
    let workload_sig = key.sign(&[1; 32]);
    let parsed = parse_signed_gate_decision(&envelope(&bytes, &workload_sig.to_bytes())).unwrap();
    assert!(verify_gate_decision_signature(&parsed, &public).is_err());
    assert!(
        parse_signed_gate_decision(include_bytes!(
            "../../../tests/fixtures/admin_tooling/demo.workflow.yaml.sig"
        ))
        .is_err()
    );
}

#[test]
fn gate_authorization_wire_each_payload_field_is_bound() {
    let decision = vector();
    let original = std::str::from_utf8(decision.payload_bytes()).unwrap();
    let payload: Value = serde_json::from_str(original).unwrap();
    for (field, replacement) in [
        ("request_id", json!("req-02")),
        ("request_sha256", json!("00".repeat(32))),
        ("installation_id", json!("home-02")),
        ("run_id", json!("run-02")),
        ("gate_id", json!("other")),
        ("key_id", json!("00".repeat(32))),
        ("decision", json!("rejected")),
        ("reason", json!("Different reason")),
        ("signed_at_ms", json!(124)),
    ] {
        let raw = original.replacen(
            &format!("\"{field}\":{}", payload[field]),
            &format!("\"{field}\":{replacement}"),
            1,
        );
        assert_ne!(raw, original, "{field}");
        let tampered =
            parse_signed_gate_decision(&envelope(raw.as_bytes(), &decision.signature_bytes()))
                .unwrap();
        assert!(
            verify_gate_decision_signature(&tampered, &public_key()).is_err(),
            "{field}"
        );
    }
}

#[test]
fn gate_authorization_wire_rejects_invalid_size_encoding_and_ambiguity() {
    let decision = vector();
    let signature = decision.signature_bytes();
    for invalid in [
        DECISION.replace("==", ""),
        DECISION.replace("+", "-"),
        DECISION.replacen("{", "{\"schema\":\"transist.signed_gate_decision.v1\",", 1),
        DECISION.replacen("{", "{\"extra\":null,", 1),
        DECISION.replace(
            "transist.signed_gate_decision.v1",
            "transist.signed_gate_decision.v2",
        ),
        format!("{DECISION}{{}}"),
    ] {
        assert!(parse_signed_gate_decision(invalid.as_bytes()).is_err());
    }
    let payload = std::str::from_utf8(decision.payload_bytes()).unwrap();
    for invalid in [
        payload.replace("Reviewed café", "　 "),
        payload.replace("Reviewed café", &"é".repeat(2049)),
        payload.replace("123", "-1"),
        payload.replace("123", "18446744073709551616"),
        payload.replace(
            "transist.signed_gate_decision.v1",
            "transist.signed_gate_decision.v2",
        ),
        payload.replace(
            "\"signed_at_ms\":123",
            "\"signed_at_ms\":123,\"signed_at_ms\":124",
        ),
        payload.replacen('{', "{\"extra\":null,", 1),
        payload.replace("d8a7834b", "D8a7834b"),
    ] {
        assert!(parse_signed_gate_decision(&envelope(invalid.as_bytes(), &signature)).is_err());
    }
    assert!(parse_signed_gate_decision(&envelope(&[255], &signature)).is_err());
    assert!(parse_signed_gate_decision(&envelope(payload.as_bytes(), &[0; 63])).is_err());
    let mut padded = DECISION.as_bytes().to_vec();
    padded.resize(MAX_SIGNED_DECISION_BYTES, b' ');
    parse_signed_gate_decision(&padded).unwrap();
    padded.push(b' ');
    assert!(parse_signed_gate_decision(&padded).is_err());
    let max_reason = payload.replace("Reviewed café", &"é".repeat(2048));
    parse_signed_gate_decision(&envelope(max_reason.as_bytes(), &signature)).unwrap();
}
