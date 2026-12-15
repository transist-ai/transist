// SPDX-License-Identifier: MPL-2.0
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
use transist_core::gate_authorization::{
    decode_gate_public_key, gate_authorization_request_digest, parse_signed_gate_decision,
    verify_gate_decision_context, verify_gate_decision_signature,
};

#[test]
fn gate_authorization_export_verifies_signed_context_but_does_not_attest_runtime_metadata() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::{Value, json};
    let temp = tempfile::tempdir().unwrap();
    let evidence = temp.path().join("evidence.json");
    let public = temp.path().join("reviewer.pub");
    let fixture_key = json!({
        "schema": "transist.trust_root.v1", "name": "reviewer",
        "key_id": "1eea7b5feb09e066233bbe74d9b74740aeef38762312232c50da17ac79fe377c",
        "public_key": include_str!("../../tests/fixtures/gate_authorization/public-key.b64").trim(),
    });
    let mut record = json!({
        "schema": "transist.accepted_gate_decision.v1",
        "request": include_str!("../../tests/fixtures/gate_authorization/request.json"),
        "signed_decision": include_str!("../../tests/fixtures/gate_authorization/decision.json"),
        "approver": {"id": "reviewer", "display": "Test reviewer", "key": fixture_key,
          "grant": {"workflow_id": "demo", "workflow_version": "0.1.0", "gate_id": "approval", "decision": "approved"}},
        "accepted_at_ms": 456,
    });
    let write = |path: &std::path::Path, value: &Value| {
        fs::write(path, serde_json::to_vec(value).unwrap()).unwrap()
    };
    write(&public, &fixture_key);
    write(&evidence, &record);
    let verify = |p| transist_admin::gate::verify_gate_evidence(&evidence, p);
    assert_eq!(verify(None).unwrap()["independent_key_match"], "unknown");
    assert_eq!(
        verify(Some(&public)).unwrap()["independent_key_match"],
        "matched"
    );
    record["accepted_at_ms"] = json!(987);
    write(&evidence, &record);
    let verified = verify(None).unwrap();
    assert_eq!(verified["signature"], "verified");
    assert_eq!(verified["runtime_recorded_acceptance_time_ms"], 987);
    let mut other_request = record.clone();
    other_request["request"] = json!(
        record["request"]
            .as_str()
            .unwrap()
            .replace("home-01", "other-home")
    );
    write(&evidence, &other_request);
    assert!(verify(None).is_err());
    let mut envelope: Value =
        serde_json::from_str(record["signed_decision"].as_str().unwrap()).unwrap();
    let payload = String::from_utf8(
        STANDARD
            .decode(envelope["payload"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    envelope["payload"] =
        json!(STANDARD.encode(payload.replace("Reviewed café", "Changed reason")));
    let mut changed_reason = record.clone();
    changed_reason["signed_decision"] = json!(envelope.to_string());
    write(&evidence, &changed_reason);
    assert!(verify(None).is_err());
    record.as_object_mut().unwrap().remove("signed_decision");
    write(&evidence, &record);
    assert!(
        verify(None)
            .unwrap_err()
            .to_string()
            .contains("insufficient")
    );
}

#[test]
fn gate_split_signoff_offline_signer_refuses_third_outcome_even_if_listed() {
    let temp = tempfile::tempdir().unwrap();
    let raw = include_bytes!("../../tests/fixtures/gate_authorization/request.json");
    let request = temp.path().join("request.json");
    fs::write(&request, raw).unwrap();
    let output = temp.path().join("signed.json");
    let error = transist_admin::gate::sign_gate_decision(
        &request,
        &gate_authorization_request_digest(raw),
        &temp.path().join("nonexistent.key"),
        transist_protocol::gate_authorization::GateOutcome::RequestChanges,
        "not a sign-off outcome",
        &output,
    )
    .unwrap_err();
    assert!(error.to_string().contains("only approved or rejected"));
    assert!(!output.exists());
}

#[test]
fn gate_authorization_cli_requires_digest_reason_and_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let request = temp.path().join("request.json");
    let private = temp.path().join("reviewer.key");
    let public = temp.path().join("reviewer.pub");
    let output = temp.path().join("signed.json");
    let raw = include_bytes!("../../tests/fixtures/gate_authorization/request.json");
    fs::write(&request, raw).unwrap();
    transist_admin::key::generate_key("reviewer", &private).unwrap();
    transist_admin::key::export_public_key(&private, &public).unwrap();
    let sign = |digest: &str, reason: &str, answer: &[u8]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_transist-admin"))
            .args(["gate", "sign", "--request"])
            .arg(&request)
            .args(["--expected-sha256", digest, "--private-key-file"])
            .arg(&private)
            .args(["--decision", "approved", "--reason", reason, "--output"])
            .arg(&output)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if !answer.is_empty() {
            child.stdin.take().unwrap().write_all(answer).unwrap();
        }
        child.wait_with_output().unwrap()
    };
    let digest = gate_authorization_request_digest(raw);
    assert!(!sign(&"0".repeat(64), "reviewed", b"").status.success());
    assert!(!sign(&digest, "  ", b"").status.success());
    assert!(!sign(&digest, "reviewed", b"no\n").status.success());
    assert!(!output.exists());
    let result = sign(&digest, "reviewed\u{1b}", b"sign\n");
    assert!(result.status.success());
    assert!(!result.stderr.contains(&0x1b));
    let signed = parse_signed_gate_decision(&fs::read(&output).unwrap()).unwrap();
    let key = decode_gate_public_key(&transist_admin::signature::load_trust_root(&public).unwrap())
        .unwrap();
    verify_gate_decision_signature(&signed, &key).unwrap();
    verify_gate_decision_context(&signed, raw).unwrap();
}
