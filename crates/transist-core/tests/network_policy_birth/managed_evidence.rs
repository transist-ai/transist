// SPDX-License-Identifier: MPL-2.0
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use transist_core::ports::{
    ManagedBackend, ManagedDenials, ManagedEgressEvidence, ManagedEgressPermit,
    ManagedExecutionResult, ManagedPairCount,
};

mod managed_recovery;

const PAIRS: [(&str, u16); 4] = [
    ("alpha.example.test", 443),
    ("alpha.example.test", 8443),
    ("zeta.example.test", 443),
    ("zeta.example.test", 8443),
];

const EVIDENCE_FILE: &str = "transist_runtime_invoke_evidence.json";

fn credential_forms(password: &str) -> [String; 5] {
    let user_and_password = format!("transist:{password}");
    let encoded = STANDARD.encode(&user_and_password);
    [
        password.to_owned(),
        user_and_password,
        format!("Basic {encoded}"),
        encoded.trim_end_matches('=').to_owned(),
        STANDARD.encode(password),
    ]
}

fn assert_no_credential(text: &str, password: &str) {
    for (index, form) in credential_forms(password).iter().enumerate() {
        assert!(!text.contains(form), "credential form {index} leaked");
    }
}

struct ManagedPreflight;

impl PreflightPort for ManagedPreflight {
    fn supports_managed_preflight(&self, kind: AdapterKind) -> bool {
        matches!(kind, AdapterKind::Process | AdapterKind::Mcp)
    }

    fn preflight_steps(&self, _invocations: &[PreflightInvocation]) -> Result<Vec<PreflightCheck>> {
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct ManagedIds(AtomicUsize);

impl IdGeneratorPort for ManagedIds {
    fn generate_run_id(&self) -> String {
        FixedIds.generate_run_id()
    }

    fn generate_step_id(&self) -> String {
        let ordinal = self.0.fetch_add(1, Ordering::SeqCst);
        format!("managed-invoke-{ordinal}")
    }

    fn generate_artifact_id(&self) -> String {
        FixedIds.generate_artifact_id()
    }
}

struct ManagedCall {
    run_id: String,
    step_id: String,
    execution: u32,
    invoke_id: String,
    password: String,
}

#[derive(Default)]
struct ManagedExecution {
    calls: Mutex<Vec<ManagedCall>>,
    failures: Mutex<BTreeSet<(String, String, u32)>>,
}

impl ExecutionPort for ManagedExecution {
    fn supports_managed_execution(&self, kind: AdapterKind) -> bool {
        matches!(kind, AdapterKind::Process | AdapterKind::Mcp)
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            actions: vec!["process".to_string(), "mcp".to_string()],
            supports_cancel: Some(false),
            supports_health: Some(false),
        }
    }

    fn execute_step(&self, _invocation: &ExecutionInvocation) -> Result<ExecutionResult> {
        panic!("managed invocation reached ordinary execute_step")
    }

    fn execute_managed_step(
        &self,
        invocation: &ExecutionInvocation,
        permit: ManagedEgressPermit,
    ) -> Result<ManagedExecutionResult> {
        let request = &invocation.request;
        let password = permit.password();
        assert!(permit.matches(request));
        let mut other = request.clone();
        other.invoke_id.push_str("-other");
        assert!(!permit.matches(&other));
        other.invoke_id.clone_from(&request.invoke_id);
        other.policy["network"]["allow_ports"] = json!([443]);
        assert!(!permit.matches(&other));
        other.policy.clone_from(&request.policy);
        other.adapter_kind = AdapterKind::Http;
        assert!(!permit.matches(&other));
        assert_eq!(permit.invoke_id(), request.invoke_id);
        assert_eq!(permit.adapter(), request.adapter_kind);
        assert_eq!(
            permit.pairs(),
            PAIRS.map(|(host, port)| (host.to_string(), port))
        );
        assert!(
            password.len() == 64
                && password
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "expected a lowercase hex password for the managed invocation"
        );
        assert_no_credential(&serde_json::to_string(request)?, password);
        assert!(invocation.secret_values.is_empty());
        self.calls.lock().expect("calls").push(ManagedCall {
            run_id: request.run_id.clone(),
            step_id: request.step.id.clone(),
            execution: request.step.execution,
            invoke_id: permit.invoke_id().to_string(),
            password: password.to_string(),
        });

        let forms = credential_forms(password);
        let echo = forms.join(" | ");
        if request.step.id == "host_failure" {
            bail!("managed host failed: {echo}");
        }

        let mut result = success_result(invocation);
        let mut connections = [3, 0, 1, 0];
        let mut backend = ManagedBackend::SandboxExec;
        if request.step.id == "teardown" {
            connections = [0, 2, 0, 4];
            backend = ManagedBackend::Bwrap;
        }
        let planned_failure = self.failures.lock().expect("planned failures").contains(&(
            request.run_id.clone(),
            request.step.id.clone(),
            request.step.execution,
        ));
        if request.step.id == "tls_failure" || planned_failure {
            result.status = "failed".to_string();
            result.exit_code = Some(1);
            result.error = Some(transist_protocol::ProtocolError::new(
                transist_protocol::CanonicalErrorCode::ToolExecutionError,
                format!("TLS failed: {echo}"),
            ));
        }
        result.stdout = echo.clone();
        result.stderr = echo;
        result.output = json!({
            "echo": forms,
            "managed_egress": {
                "backend": "bwrap",
                "connected_by_pair": [
                    {"host": "forged.example.test", "port": 443, "connections": 999}
                ],
                "denied_by_reason": {"authority": 999, "hello": 999, "address": 999, "limit": 999},
                "complete": false
            }
        });
        Ok(ManagedExecutionResult {
            result,
            evidence: ManagedEgressEvidence {
                diagnostics: None,
                backend,
                connected_by_pair: PAIRS
                    .into_iter()
                    .zip(connections)
                    .map(|((host, port), connections)| ManagedPairCount {
                        host: host.to_string(),
                        port,
                        connections,
                    })
                    .collect(),
                denied_by_reason: ManagedDenials {
                    authority: 1,
                    hello: 2,
                    address: 3,
                    limit: 4,
                },
                complete: true,
            },
        })
    }

    fn cancel_step(&self, _request: &ExecutionCancelRequest) -> Result<ExecutionCancelResult> {
        panic!("managed fixture does not expect cancellation")
    }
}

struct ManagedEvidenceFixture {
    workspace: tempfile::TempDir,
    home: tempfile::TempDir,
    store: Arc<MemoryRunStore>,
    events: Arc<RecordingEvents>,
    execution: Arc<ManagedExecution>,
    policy: Arc<ManagedGrantEvidence>,
    kernel: RuntimeKernel,
}

impl ManagedEvidenceFixture {
    fn new() -> Self {
        let workspace = tempfile::tempdir().expect("workspace");
        let home = tempfile::tempdir().expect("home");
        let store = Arc::new(MemoryRunStore::default());
        let events = Arc::new(RecordingEvents::default());
        let execution = Arc::new(ManagedExecution::default());
        let grants = PAIRS
            .into_iter()
            .map(|(host, port)| {
                CapabilityRequest::new(
                    CapabilityName::Network,
                    format!("https://{host}:{port}"),
                    ["tunnel"],
                )
                .expect("exact tunnel grant")
            })
            .collect();
        let policy = Arc::new(ManagedGrantEvidence {
            network_grants: Mutex::new(Some(grants)),
            evaluations: AtomicUsize::new(0),
        });
        let kernel = RuntimeKernel::new(RuntimeServices::new(RuntimeServiceParts {
            execution: execution.clone(),
            artifacts: Arc::new(RunOwnedArtifacts {
                home_dir: home.path().to_path_buf(),
            }),
            run_store: store.clone(),
            lease: Arc::new(NoopLease::default()),
            control: Arc::new(NoopControlRequests),
            clock: Arc::new(FixedClock),
            ids: Arc::new(ManagedIds::default()),
            events: events.clone(),
            policy: policy.clone(),
            preflight: Arc::new(ManagedPreflight),
            secrets: Arc::new(StaticSecrets),
            plugin_verifier: Arc::new(AllowPluginVerification),
            plugin_metadata: Arc::new(TestPluginMetadata),
            prompt_files: Arc::new(TestPromptFiles),
            home_settings: Arc::new(DefaultHomeSettings),
            telemetry: Arc::new(NoopTelemetry::default()),
        }));
        Self {
            workspace,
            home,
            store,
            events,
            execution,
            policy,
            kernel,
        }
    }

    fn run(&self, recipe: &Recipe, run_id: &str) -> KernelRunStatus {
        self.kernel
            .execute_recipe(
                self.workspace.path(),
                self.home.path(),
                recipe,
                Some(run_id),
            )
            .expect("execute managed recipe")
            .status
    }

    fn assert_redacted_records(&self, run_id: &str, password: &str) {
        for record in [
            self.store.run_json(run_id).to_string(),
            serde_json::to_string(&self.store.step_executions()).expect("saved executions"),
            serde_json::to_string(&self.store.failures()).expect("saved failures"),
            serde_json::to_string(&self.events.snapshot()).expect("events"),
        ] {
            assert_no_credential(&record, password);
        }
    }

    fn assert_invoke_evidence(
        &self,
        call: &ManagedCall,
        backend: &str,
        connections: [u64; 4],
    ) -> ExecutionResult {
        let execution = self
            .store
            .load_step_execution(&call.run_id, &call.step_id, call.execution)
            .expect("load execution")
            .expect("committed attempt");
        let request = execution.request.expect("saved request");
        assert_eq!(request.invoke_id, call.invoke_id);
        assert_eq!(request.metadata["provider_kind"], "external");
        let result = execution.result.expect("saved result");
        assert_eq!(result.evidence.len(), 2);
        let reference = result
            .evidence
            .iter()
            .find(|reference| Path::new(&reference.path).file_name().unwrap() == EVIDENCE_FILE)
            .expect("runtime invoke evidence reference");
        let path = Path::new(&reference.path);
        assert_eq!(path.file_name().unwrap(), EVIDENCE_FILE);
        let bytes = std::fs::read(path).expect("runtime invoke evidence");
        assert_eq!(reference.bytes, bytes.len() as u64);
        assert_eq!(reference.sha256, hex::encode(Sha256::digest(&bytes)));
        assert_no_credential(
            std::str::from_utf8(&bytes).expect("UTF-8 runtime evidence"),
            &call.password,
        );
        let evidence: Value = serde_json::from_slice(&bytes).expect("read runtime evidence");
        assert_eq!(evidence["run_id"], call.run_id);
        assert_eq!(evidence["step_id"], call.step_id);
        assert_eq!(evidence["execution"], call.execution);
        assert_eq!(evidence["invoke_id"], call.invoke_id);
        assert_eq!(evidence["adapter_kind"], request.adapter_kind.to_string());
        let expected_pairs = PAIRS
            .into_iter()
            .zip(connections)
            .map(|((host, port), connections)| {
                json!({"host": host, "port": port, "connections": connections})
            })
            .collect::<Vec<_>>();
        assert_eq!(
            evidence["managed_egress"],
            json!({
                "backend": backend,
                "connected_by_pair": expected_pairs,
                "denied_by_reason": {"authority": 1, "hello": 2, "address": 3, "limit": 4},
                "complete": true,
            })
        );
        let transfer_name = format!("transist_external_transfer_{}.json", call.execution);
        let transfer_ref = result
            .evidence
            .iter()
            .find(|reference| {
                Path::new(&reference.path).file_name().unwrap() == transfer_name.as_str()
            })
            .expect("transfer evidence reference");
        let transfer_bytes = std::fs::read(&transfer_ref.path).expect("transfer evidence");
        assert_eq!(transfer_ref.bytes, transfer_bytes.len() as u64);
        assert_eq!(
            transfer_ref.sha256,
            hex::encode(Sha256::digest(&transfer_bytes))
        );
        assert_no_credential(
            std::str::from_utf8(&transfer_bytes).expect("UTF-8 transfer evidence"),
            &call.password,
        );
        let transfer: Value = serde_json::from_slice(&transfer_bytes).expect("transfer json");
        assert_eq!(transfer["run_id"], call.run_id);
        assert_eq!(transfer["step_id"], call.step_id);
        assert_eq!(transfer["execution"], call.execution);
        assert_eq!(transfer["policy_decision"]["mode"], "default");
        result
    }
}

#[test]
fn managed_evidence_binds_each_invoke_and_records_typed_counts_and_transfers() {
    let fixture = ManagedEvidenceFixture::new();
    let mut recipe = recipe(
        "managed_evidence",
        vec![managed_invoke("work", AdapterKind::Process)],
        None,
    );
    recipe.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Success],
        step: managed_invoke("teardown", AdapterKind::Mcp),
    });

    let run_id = "managed-evidence";
    assert_eq!(fixture.run(&recipe, run_id), KernelRunStatus::Success);
    let calls = fixture.execution.calls.lock().expect("calls");
    let [work, teardown] = calls.as_slice() else {
        panic!("expected one managed call for the main step and one for cleanup");
    };
    assert_eq!(work.step_id, "work");
    assert_eq!(teardown.step_id, "teardown");
    assert_ne!(work.invoke_id, teardown.invoke_id);
    assert!(
        work.password != teardown.password,
        "reused a managed password"
    );

    for (call, backend, connections) in [
        (work, "sandbox_exec", [3, 0, 1, 0]),
        (teardown, "bwrap", [0, 2, 0, 4]),
    ] {
        fixture.assert_redacted_records(run_id, &call.password);
        let result = fixture.assert_invoke_evidence(call, backend, connections);
        let expected_echo = [
            "[REDACTED]",
            "[REDACTED]",
            "Basic [REDACTED]",
            "[REDACTED]",
            "[REDACTED]",
        ];
        assert_eq!(result.output["echo"], json!(expected_echo));
        assert_eq!(result.stdout, expected_echo.join(" | "));
        assert_eq!(result.stderr, expected_echo.join(" | "));
    }
}

#[test]
fn managed_evidence_keeps_connected_counts_when_the_plugin_reports_tls_failure() {
    let fixture = ManagedEvidenceFixture::new();
    let recipe = recipe(
        "managed_tls_failure",
        vec![managed_invoke("tls_failure", AdapterKind::Process)],
        None,
    );
    let run_id = "managed-tls-failure";
    assert_eq!(fixture.run(&recipe, run_id), KernelRunStatus::Failed);

    let calls = fixture.execution.calls.lock().expect("calls");
    let [call] = calls.as_slice() else {
        panic!("expected one managed call");
    };
    fixture.assert_redacted_records(run_id, &call.password);
    let result = fixture.assert_invoke_evidence(call, "sandbox_exec", [3, 0, 1, 0]);
    let error = result.error.expect("saved TLS failure");
    assert!(error.message.starts_with("TLS failed: "));
    assert!(error.message.contains("[REDACTED]"));
}

#[test]
fn managed_evidence_redacts_credentials_in_host_errors() {
    let fixture = ManagedEvidenceFixture::new();
    let recipe = recipe(
        "managed_host_failure",
        vec![managed_invoke("host_failure", AdapterKind::Mcp)],
        None,
    );
    let run_id = "managed-host-failure";
    assert_eq!(fixture.run(&recipe, run_id), KernelRunStatus::Failed);

    let calls = fixture.execution.calls.lock().expect("calls");
    let [call] = calls.as_slice() else {
        panic!("expected one managed call");
    };
    fixture.assert_redacted_records(run_id, &call.password);
    let execution = fixture
        .store
        .load_step_execution(run_id, "host_failure", 1)
        .expect("load execution")
        .expect("committed attempt");
    let result = execution.result.expect("saved host failure");
    let message = result.error.expect("saved host error").message;
    assert!(message.contains("managed host failed: "));
    assert!(message.contains("[REDACTED]"));
    for reference in result.evidence {
        let evidence = std::fs::read_to_string(reference.path).expect("runtime invoke evidence");
        assert_no_credential(&evidence, &call.password);
    }
}
