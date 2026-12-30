// SPDX-License-Identifier: MPL-2.0

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use transist::{RuntimeOperatingMode, TransistContext};
use transist_core::ports::{
    ExecutionCancelRequest, ExecutionCancelResult, ExecutionInvocation, ExecutionPort,
    HomeSettingsPort, ManagedBackend, ManagedDenials, ManagedEgressEvidence, ManagedEgressPermit,
    ManagedExecutionResult, ManagedPairCount, PluginActionMetadata, PluginMetadataPort,
    PluginVerificationPort, PreflightInvocation, PreflightPort, PromptFilePort,
    PromptFileReference,
};
use transist_core::{
    AssetLock, KernelRunStatus, NoopTelemetry, PreflightCheck, RuntimeKernel, RuntimeServiceParts,
    RuntimeServices, TRUST_DECISION_SCHEMA_V1, TrustDecisionRecord, TrustSubjectDecision,
    bind_and_materialize_recipe,
};
use transist_policy::{LocalAllowConfig, LocalAllowlistPolicy, StaticPolicy};
use transist_protocol::{
    AdapterCapabilities, AdapterKind, CanonicalErrorCode, ExecutionResult, HomeSettings,
    InvokeTiming, ProtocolError, ProviderKind, Recipe, TEP_INVOKE_RESULT_TYPE_V1,
    TEP_PROTOCOL_VERSION_V1,
};
use transist_storage_local::{
    EnvSecretProvider, LocalArtifactStore, LocalClock, LocalControlRequestStore, LocalEventSink,
    LocalIdGenerator, LocalRunStore, LocalStorageConfig, shared_lease_store,
};

use super::runtime_test_support::{write_fixture_process_plugin_dir, write_flow};

const RUN: &str = "managed-reporting";
const PLUGIN: &str = "fixture.process";
const PAIRS: [(&str, u16); 2] = [("api.example.test", 8443), ("cdn.example.test", 8443)];
const NO_DENIALS: ManagedDenials = ManagedDenials {
    authority: 0,
    hello: 0,
    address: 0,
    limit: 0,
};
const DENIALS: ManagedDenials = ManagedDenials {
    authority: 1,
    hello: 2,
    address: 3,
    limit: 4,
};

#[derive(Clone, Copy)]
struct Attempt {
    step: &'static str,
    connections: [u64; 2],
    denials: ManagedDenials,
}

fn pair_counts(connections: [u64; 2]) -> Vec<ManagedPairCount> {
    PAIRS
        .into_iter()
        .zip(connections)
        .map(|((host, port), connections)| ManagedPairCount {
            host: host.into(),
            port,
            connections,
        })
        .collect()
}

struct ReportingHost {
    provider: ProviderKind,
    attempts: Vec<Attempt>,
}

impl ExecutionPort for ReportingHost {
    fn supports_managed_execution(&self, kind: AdapterKind) -> bool {
        kind == AdapterKind::Process
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            actions: vec!["emit".into()],
            supports_cancel: None,
            supports_health: None,
        }
    }

    fn execute_step(&self, _: &ExecutionInvocation) -> Result<ExecutionResult> {
        panic!("managed invocation reached ordinary dispatch");
    }

    fn cancel_step(&self, _: &ExecutionCancelRequest) -> Result<ExecutionCancelResult> {
        bail!("unexpected cancellation")
    }

    fn execute_managed_step(
        &self,
        invocation: &ExecutionInvocation,
        permit: ManagedEgressPermit,
    ) -> Result<ManagedExecutionResult> {
        let request = &invocation.request;
        assert!(permit.matches(request));
        assert_eq!(
            permit.pairs(),
            PAIRS.map(|(host, port)| (host.to_owned(), port))
        );
        assert_eq!(request.metadata["provider_kind"], self.provider.as_str());
        assert_eq!(request.step.execution, 1);
        let attempt = self
            .attempts
            .iter()
            .find(|attempt| attempt.step == request.step.id)
            .expect("fixture attempt");
        let denied = attempt.denials != NO_DENIALS;
        Ok(ManagedExecutionResult {
            result: ExecutionResult {
                message_type: TEP_INVOKE_RESULT_TYPE_V1.into(),
                protocol_version: TEP_PROTOCOL_VERSION_V1.into(),
                invoke_id: request.invoke_id.clone(),
                run_id: request.run_id.clone(),
                step_id: request.step.id.clone(),
                execution: request.step.execution,
                status: if denied { "failed" } else { "success" }.into(),
                exit_code: Some(i32::from(denied)),
                stdout: String::new(),
                stderr: String::new(),
                timing: InvokeTiming {
                    started_at: "0".into(),
                    finished_at: "0".into(),
                    duration_ms: 0,
                },
                artifacts: Vec::new(),
                evidence: Vec::new(),
                metrics: BTreeMap::new(),
                output: json!({}),
                metrics_validation_errors: 0,
                usage: None,
                error: denied.then(|| {
                    ProtocolError::new(CanonicalErrorCode::PolicyDenied, "fixture broker denial")
                }),
            },
            evidence: ManagedEgressEvidence {
                diagnostics: None,
                backend: ManagedBackend::SandboxExec,
                connected_by_pair: pair_counts(attempt.connections),
                denied_by_reason: attempt.denials,
                complete: true,
            },
        })
    }
}

impl PreflightPort for ReportingHost {
    fn supports_managed_preflight(&self, kind: AdapterKind) -> bool {
        kind == AdapterKind::Process
    }

    fn preflight_steps(&self, _: &[PreflightInvocation]) -> Result<Vec<PreflightCheck>> {
        Ok(Vec::new())
    }
}

impl PluginMetadataPort for ReportingHost {
    fn resolve_action(
        &self,
        plugin: &str,
        version: &str,
        action: &str,
    ) -> Result<Option<PluginActionMetadata>> {
        assert_eq!((plugin, version, action), (PLUGIN, "1.0.0", "emit"));
        Ok(Some(PluginActionMetadata {
            provider_kind: self.provider,
            secret_inputs: Vec::new(),
        }))
    }

    fn resolve_network_origin(&self, _: &str, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

impl PluginVerificationPort for ReportingHost {
    fn verify_plugin_digest(&self, home: &Path, lock: &AssetLock) -> Result<()> {
        let plugin = home.join("plugins").join(&lock.ref_id).join("1.0.0");
        assert_eq!(transist_plugins::plugin_dir_sha256(&plugin)?, lock.sha256);
        Ok(())
    }
}

impl PromptFilePort for ReportingHost {
    fn resolve_prompt_file(
        &self,
        _: &str,
        _: Option<&Path>,
        _: &str,
    ) -> Result<PromptFileReference> {
        bail!("fixture does not use prompt files")
    }
}

impl HomeSettingsPort for ReportingHost {
    fn load_settings(&self, home: &Path) -> Result<HomeSettings> {
        transist_compiler::settings::load_home_settings(home)
    }
}

fn run_fixture(
    repo: &Path,
    provider: ProviderKind,
    trusted: bool,
    legacy: bool,
    attempts: &[Attempt],
    expected_status: KernelRunStatus,
) -> TransistContext {
    let home = repo.join("home");
    transist::init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone).expect("init home");
    let context = TransistContext::with_home(repo, &home);
    let plugin_dir = repo.join("reporting-plugin");
    write_fixture_process_plugin_dir(&plugin_dir);
    let manifest = plugin_dir.join("plugin.yaml");
    let mut definition = fs::read_to_string(&manifest).expect("read fixture manifest");
    writeln!(definition, "default_provider_kind: {provider}").unwrap();
    fs::write(&manifest, definition).expect("set fixture provider kind");
    context
        .install_plugin_file(&manifest)
        .expect("install fixture plugin");
    let workspace = repo.join("workspace");
    fs::create_dir(&workspace).expect("create isolated workspace");
    let mut source = format!(
        r#"
schema: transist.flow.v1
id: managed_reporting
version: v1
plugins:
  {PLUGIN}: 1.0.0
workspace:
  path: {}
  access: read_only
steps:
"#,
        workspace.display()
    );
    for attempt in attempts {
        write!(
            source,
            r#"  - id: {}
    uses: process:{PLUGIN}/emit
    with: {{}}
    network:
      mode: managed
      allow_hosts: [cdn.example.test, api.example.test]
      allow_ports: [8443]
      tls_required: true
"#,
            attempt.step
        )
        .unwrap();
    }
    let flow = write_flow(repo, "managed-reporting.flow.yaml", &source);
    let compiled = context
        .compile_flow_file(&flow)
        .expect("compile managed flow");
    let recipe: Recipe =
        yaml_serde::from_slice(&fs::read(compiled).expect("read recipe")).expect("parse recipe");
    let host = Arc::new(ReportingHost {
        provider,
        attempts: attempts.to_vec(),
    });
    let bound = bind_and_materialize_recipe(
        &home,
        repo,
        &recipe,
        BTreeMap::new(),
        false,
        host.as_ref(),
        host.as_ref(),
    )
    .expect("materialize the fixture grants");
    let policy = LocalAllowlistPolicy::new(
        Arc::new(StaticPolicy::permissive()),
        LocalAllowConfig {
            capabilities: Some(
                bound
                    .recipe
                    .capabilities
                    .values()
                    .flatten()
                    .cloned()
                    .collect(),
            ),
            enforce_capabilities: true,
            ..Default::default()
        },
        Default::default(),
    );
    let config = LocalStorageConfig::new(&home);
    let owner = transist::runtime_owner_identity().expect("runtime owner");
    let kernel = RuntimeKernel::new(RuntimeServices::new(RuntimeServiceParts {
        execution: host.clone(),
        artifacts: Arc::new(LocalArtifactStore::new(config.clone())),
        run_store: Arc::new(LocalRunStore::new(config.clone())),
        lease: shared_lease_store(&home, owner.clone()),
        control: Arc::new(LocalControlRequestStore::new(&home, Some(owner))),
        clock: Arc::new(LocalClock),
        ids: Arc::new(LocalIdGenerator),
        events: Arc::new(LocalEventSink::new(config)),
        policy: Arc::new(policy),
        preflight: host.clone(),
        secrets: Arc::new(EnvSecretProvider),
        plugin_verifier: host.clone(),
        plugin_metadata: host.clone(),
        prompt_files: host.clone(),
        home_settings: host,
        telemetry: Arc::new(NoopTelemetry),
    }));
    let trust = trusted.then(|| TrustDecisionRecord {
        schema: TRUST_DECISION_SCHEMA_V1.into(),
        run_id: RUN.into(),
        trusted_execution_mode: true,
        decision: "allowed".into(),
        workflow: TrustSubjectDecision {
            id: recipe.workflow.id.clone(),
            version: recipe.workflow.version.clone(),
            digest: hex::encode(Sha256::digest(source.as_bytes())),
            signature_verified: true,
            signer_key_id: Some("fixture-key".into()),
            reason_code: None,
            trust_decision: "verified".into(),
        },
        plugins: Vec::new(),
        reason_code: None,
        failed_verification_type: None,
        organization_id: None,
        policy_revision: None,
        decided_at_ms: 1,
    });
    kernel
        .prepare_recipe_with_trust(
            repo,
            &home,
            &recipe,
            Some(RUN),
            BTreeMap::new(),
            trusted,
            trust,
            false,
        )
        .expect("prepare managed fixture");
    let root = context.run_root(RUN).unwrap();
    for name in ["state.json", "provenance.json"] {
        let path = root.join(name);
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(record["transfer_recording"], "always");
        assert_eq!(record["trusted_execution_mode"], trusted);
        if legacy {
            // Model a run born before the recording marker was introduced.
            record.as_object_mut().unwrap().remove("transfer_recording");
            fs::write(&path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
        }
    }
    let report = kernel
        .run_prepared_run(repo, &home, RUN)
        .expect("run managed fixture");
    assert_eq!(report.status, expected_status, "{report:?}");
    for name in ["state.json", "provenance.json"] {
        let record: Value = serde_json::from_slice(&fs::read(root.join(name)).unwrap()).unwrap();
        if legacy {
            assert!(record.get("transfer_recording").is_none());
        } else {
            assert_eq!(record["transfer_recording"], "always");
        }
    }
    context
}

fn snapshot_files(root: &Path) -> BTreeMap<PathBuf, Option<(SystemTime, Vec<u8>)>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root).expect("list fixture files") {
        let entry = entry.expect("directory entry");
        let path = entry.path();
        let kind = entry.file_type().expect("fixture file type");
        if kind.is_dir() {
            files.extend(snapshot_files(&path));
            files.insert(path, None);
        } else {
            assert!(
                kind.is_file(),
                "unexpected fixture entry: {}",
                path.display()
            );
            let modified = entry.metadata().unwrap().modified().unwrap();
            let bytes = fs::read(&path).expect("read fixture file");
            files.insert(path, Some((modified, bytes)));
        }
    }
    files
}

fn inspect_reports(context: &TransistContext) -> (Value, Value, String) {
    let home = context.home_dir();
    let before = snapshot_files(home);
    let transfers = context
        .run_tree_transfer_summary(RUN)
        .expect("query transfers");
    let export = context.run_evidence_export(RUN).expect("export evidence");
    let json_export = serde_json::to_string(&export).expect("serialize evidence export");
    let raw: Value = serde_json::from_str(&json_export).expect("read exported JSON");
    assert_eq!(raw["run_tree_transfer_summary"], json!(transfers));
    assert_eq!(
        export.provenance.external_transfer_summary.count,
        transfers.total_count as u64
    );
    assert!(export.provenance.finalized_at_ms.is_some());
    assert!(!export.provenance.local_only_mode);
    assert_eq!(
        snapshot_files(home),
        before,
        "inspection changed the runtime home"
    );
    (
        json!(transfers),
        raw["managed_egress_summary"].clone(),
        export.markdown,
    )
}

#[test]
fn managed_reporting_separates_external_dispatches_from_broker_connections() {
    for (provider, trusted, legacy, connections, recorded, completeness) in [
        (ProviderKind::External, false, false, [2, 1], 1, "complete"),
        (ProviderKind::External, true, false, [0, 0], 1, "complete"),
        (ProviderKind::Local, false, false, [1, 1], 0, "complete"),
        (ProviderKind::External, false, true, [0, 1], 0, "partial"),
    ] {
        let repo = tempfile::tempdir().expect("tempdir");
        let attempt = Attempt {
            step: "invoke",
            connections,
            denials: NO_DENIALS,
        };
        let context = run_fixture(
            repo.path(),
            provider,
            trusted,
            legacy,
            &[attempt],
            KernelRunStatus::Success,
        );
        let (transfers, broker, markdown) = inspect_reports(&context);
        let total: u64 = connections.into_iter().sum();
        let mode = if legacy { "disabled" } else { "enabled" };
        assert_eq!(
            transfers["runs"],
            json!([{
                "run_id": RUN, "parent_run_id": null, "recording_mode": mode, "recorded_count": recorded
            }])
        );
        assert_eq!(transfers["direct_count"], recorded);
        assert_eq!(transfers["descendant_count"], 0);
        assert_eq!(transfers["total_count"], recorded);
        assert_eq!(transfers["completeness"], completeness);
        let dispatches = transfers["dispatches"].as_array().unwrap();
        assert_eq!(dispatches.len(), recorded);
        let evidence_dir = context
            .run_root(RUN)
            .unwrap()
            .join("artifacts/invoke/execution_001/evidence");
        let transfer_files: Vec<_> = fs::read_dir(evidence_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("transist_external_transfer_")
            })
            .collect();
        assert_eq!(transfer_files.len(), recorded);
        if let [dispatch] = dispatches.as_slice() {
            assert_eq!(dispatch["step_id"], "invoke");
            assert_eq!(dispatch["execution"], 1);
            assert_eq!(dispatch["plugin_id"], PLUGIN);
            let record: Value =
                serde_json::from_slice(&fs::read(&transfer_files[0]).unwrap()).unwrap();
            if trusted {
                assert_eq!(record["policy_decision"]["mode"], "trusted_execution");
                assert!(record["content_hash"].is_string());
            } else {
                assert_eq!(record["policy_decision"]["mode"], "default");
                assert_eq!(record["provider"], PLUGIN);
                for optional in ["content_hash", "bytes_sent", "destination"] {
                    assert!(record.get(optional).is_none());
                }
            }
        }
        let gaps = transfers["gaps"].as_array().unwrap();
        if legacy {
            assert_eq!(gaps.len(), 1);
            assert_eq!(gaps[0]["code"], "recording_disabled");
        } else {
            assert!(gaps.is_empty(), "{transfers}");
        }

        assert_eq!(
            broker,
            json!({
                "run_id": RUN,
                "completeness": "complete",
                "verified_connections": total,
                "total_connections": total,
                "connected_by_pair": pair_counts(connections),
                "denied_by_reason": NO_DENIALS,
                "attempts": [{
                    "run_id": RUN, "step_id": "invoke", "execution": 1, "backend": "sandbox_exec",
                    "connected_by_pair": pair_counts(connections), "denied_by_reason": NO_DENIALS
                }],
                "gaps": []
            })
        );
        assert!(markdown.contains(&format!(
            "Recorded dispatches: **{recorded} direct, 0 descendant, {recorded} total**"
        )));
        let (transfer_markdown, managed) = markdown
            .split_once("## Managed egress\n")
            .expect("broker section");
        assert!(transfer_markdown.contains(&format!("- Completeness: `{completeness}`")));
        assert!(managed.contains("- Completeness: `complete`"));
        assert!(managed.contains(&format!("Total managed connections: **{total}**")));
        assert!(managed.contains(&format!(
            "- Run `{RUN}`, step `invoke`, execution 1: backend `sandbox_exec`, connections={total}, authority: 0, hello: 0, address: 0, limit: 0"
        )));
    }
}

#[test]
fn managed_reporting_missing_broker_evidence_preserves_recorded_dispatches() {
    let repo = tempfile::tempdir().expect("tempdir");
    let attempts = [
        Attempt {
            step: "z_connect",
            connections: [2, 0],
            denials: NO_DENIALS,
        },
        Attempt {
            step: "a_denied",
            connections: [1, 1],
            denials: DENIALS,
        },
    ];
    let context = run_fixture(
        repo.path(),
        ProviderKind::External,
        true,
        false,
        &attempts,
        KernelRunStatus::Failed,
    );
    let (transfers, complete, markdown) = inspect_reports(&context);
    assert_eq!(transfers["total_count"], 2);
    assert_eq!(transfers["completeness"], "complete");
    assert_eq!(complete["completeness"], "complete");
    assert_eq!(complete["total_connections"], 4);
    assert_eq!(complete["connected_by_pair"], json!(pair_counts([3, 1])));
    assert_eq!(complete["denied_by_reason"], json!(DENIALS));
    assert_eq!(
        complete["attempts"],
        json!([
            {
                "run_id": RUN, "step_id": "a_denied", "execution": 1, "backend": "sandbox_exec",
                "connected_by_pair": pair_counts([1, 1]), "denied_by_reason": DENIALS
            },
            {
                "run_id": RUN, "step_id": "z_connect", "execution": 1, "backend": "sandbox_exec",
                "connected_by_pair": pair_counts([2, 0]), "denied_by_reason": NO_DENIALS
            }
        ])
    );
    let (_, managed) = markdown
        .split_once("## Managed egress\n")
        .expect("broker section");
    assert!(managed.contains("`api.example.test:8443`: 3\n- `cdn.example.test:8443`: 1"));
    assert!(managed.contains(
        "### Verified denials by reason\n\n- authority: 1, hello: 2, address: 3, limit: 4"
    ));
    let (_, rows) = managed
        .split_once("### Managed attempts\n")
        .expect("attempt section");
    let rows: Vec<_> = rows
        .lines()
        .filter(|row| row.starts_with("- Run "))
        .collect();
    assert_eq!(
        rows,
        [
            "- Run `managed-reporting`, step `a_denied`, execution 1: backend `sandbox_exec`, connections=2, authority: 1, hello: 2, address: 3, limit: 4",
            "- Run `managed-reporting`, step `z_connect`, execution 1: backend `sandbox_exec`, connections=2, authority: 0, hello: 0, address: 0, limit: 0",
        ]
    );

    let runtime_file = context
        .run_root(RUN)
        .unwrap()
        .join("artifacts/a_denied/execution_001/evidence/transist_runtime_invoke_evidence.json");
    fs::remove_file(&runtime_file).expect("remove only the broker evidence file");
    let (unchanged, partial, markdown) = inspect_reports(&context);
    assert_eq!(unchanged, transfers);
    assert_eq!(partial["completeness"], "partial");
    assert_eq!(partial["verified_connections"], 2);
    assert_eq!(partial["total_connections"], Value::Null);
    assert_eq!(partial["connected_by_pair"], json!(pair_counts([2, 0])));
    assert_eq!(partial["denied_by_reason"], json!(NO_DENIALS));
    assert_eq!(
        partial["attempts"],
        json!([
            {
                "run_id": RUN, "step_id": "a_denied", "execution": 1, "backend": null,
                "connected_by_pair": null, "denied_by_reason": null
            },
            complete["attempts"][1]
        ])
    );
    assert_eq!(
        partial["gaps"],
        json!([{
            "run_id": RUN, "step_id": "a_denied", "execution": 1, "source": "broker", "code": "missing_record"
        }])
    );
    let (_, managed) = markdown
        .split_once("## Managed egress\n")
        .expect("broker section");
    assert!(managed.contains("- Completeness: `partial`"));
    assert!(managed.contains("Total managed connections: **unknown**"));
    assert!(managed.contains(
        "- Run `managed-reporting`, step `a_denied`, execution 1: backend `unknown`, connections=unknown, denials=unknown"
    ));
    assert!(managed.contains(
        "- Run `managed-reporting`, step `a_denied`, execution 1: `missing_record` (`broker`)"
    ));
}
