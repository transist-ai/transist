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
