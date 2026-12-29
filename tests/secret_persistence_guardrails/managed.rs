// SPDX-License-Identifier: MPL-2.0

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use sha2::{Digest, Sha256};
use transist::TransistContext;
use transist_core::ports::{
    ExecutionCancelRequest, ExecutionCancelResult, ExecutionInvocation, ExecutionPort,
    HomeSettingsPort, ManagedBackend, ManagedDenials, ManagedEgressEvidence, ManagedEgressPermit,
    ManagedExecutionResult, ManagedPairCount, PluginActionMetadata, PluginMetadataPort,
    PluginVerificationPort, PreflightInvocation, PreflightPort, PromptFilePort,
    PromptFileReference,
};
use transist_core::{
    AssetLock, NoopTelemetry, PreflightCheck, RuntimeKernel, RuntimeServiceParts, RuntimeServices,
    bind_and_materialize_recipe,
};
use transist_policy::{LocalAllowConfig, LocalAllowlistPolicy, StaticPolicy};
use transist_protocol::{
    AdapterCapabilities, AdapterKind, CanonicalErrorCode, ExecutionResult, FileRef, HomeSettings,
    InvokeTiming, ProtocolError, ProviderKind, Recipe, TEP_INVOKE_RESULT_TYPE_V1,
    TEP_PROTOCOL_VERSION_V1,
};
use transist_storage_local::{
    EnvSecretProvider, LocalArtifactStore, LocalClock, LocalControlRequestStore, LocalEventSink,
    LocalIdGenerator, LocalRunStore, LocalStorageConfig, shared_lease_store,
};

use super::runtime_test_support::{
    assert_no_secret_variants, init_repo, install_shell_plugin, read_events, read_execution,
    read_json, read_state, run_root, write_flow,
};

const RUN: &str = "managed-redaction";
const STEP: &str = "invoke";
const REDACTED: &str =
    "password=[REDACTED] credentials=[REDACTED] auth=Basic [REDACTED] proxy=[REDACTED]";

// Inject a host that echoes every credential form through the persistence paths.
struct ManagedEchoHost {
    return_host_error: bool,
    credentials: Mutex<Option<[String; 4]>>,
}

impl ExecutionPort for ManagedEchoHost {
    fn supports_managed_execution(&self, kind: AdapterKind) -> bool {
        kind == AdapterKind::Process
    }

    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            actions: vec!["echo".into()],
            supports_cancel: None,
            supports_health: None,
        }
    }

    fn execute_step(&self, _invocation: &ExecutionInvocation) -> Result<ExecutionResult> {
        panic!("managed invocation reached ordinary dispatch");
    }

    fn cancel_step(&self, _request: &ExecutionCancelRequest) -> Result<ExecutionCancelResult> {
        bail!("unexpected cancellation")
    }

    fn execute_managed_step(
        &self,
        invocation: &ExecutionInvocation,
        permit: ManagedEgressPermit,
    ) -> Result<ManagedExecutionResult> {
        let request = &invocation.request;
        assert_eq!(permit.invoke_id(), request.invoke_id);
        assert_eq!(permit.adapter(), AdapterKind::Process);
        assert_eq!(permit.pairs(), &[("api.example.test".to_owned(), 8443)]);

        let password = permit.password().to_owned();
        let credentials = format!("transist:{password}");
        let basic = STANDARD.encode(&credentials);
        let url = permit.proxy_url(18443);
        let echo =
            format!("password={password} credentials={credentials} auth=Basic {basic} proxy={url}");
        let previous =
            self.credentials
                .lock()
                .unwrap()
                .replace([password, credentials, basic, url]);
        assert!(previous.is_none(), "expected one managed dispatch");

        let artifact = stage_file(&request.paths.artifacts_dir, "echo.txt", &echo)?;
        let evidence = stage_file(&request.paths.evidence_dir, "echo.log", &echo)?;
        if self.return_host_error {
            bail!("managed host error: {echo}");
        }

        Ok(ManagedExecutionResult {
            result: ExecutionResult {
                message_type: TEP_INVOKE_RESULT_TYPE_V1.into(),
                protocol_version: TEP_PROTOCOL_VERSION_V1.into(),
                invoke_id: request.invoke_id.clone(),
                run_id: request.run_id.clone(),
                step_id: request.step.id.clone(),
                execution: request.step.execution,
                status: "failed".into(),
                exit_code: Some(1),
                stdout: echo.clone(),
                stderr: echo.clone(),
                timing: InvokeTiming {
                    started_at: "0".into(),
                    finished_at: "0".into(),
                    duration_ms: 0,
                },
                artifacts: vec![artifact],
                evidence: vec![evidence],
                metrics: BTreeMap::new(),
                output: json!({"__sandbox_failed__": {"message": echo}}),
                metrics_validation_errors: 0,
                usage: None,
                error: Some(ProtocolError::new(
                    CanonicalErrorCode::ToolExecutionError,
                    echo,
                )),
            },
            evidence: ManagedEgressEvidence {
                backend: ManagedBackend::SandboxExec,
                connected_by_pair: vec![ManagedPairCount {
                    host: "api.example.test".into(),
                    port: 8443,
                    connections: 0,
                }],
                denied_by_reason: ManagedDenials {
                    authority: 1,
                    ..Default::default()
                },
                diagnostics: Some({
                    let mut details = transist_core::ports::ManagedDiagnostics::default();
                    let password = permit.password();
                    details.record_denial(
                        format!("{}.{}.example.test", &password[..32], &password[32..]),
                        443,
                    );
                    details
                }),
                complete: true,
            },
        })
    }
}

impl PreflightPort for ManagedEchoHost {
    fn supports_managed_preflight(&self, kind: AdapterKind) -> bool {
        kind == AdapterKind::Process
    }

    fn preflight_steps(&self, _invocations: &[PreflightInvocation]) -> Result<Vec<PreflightCheck>> {
        Ok(Vec::new())
    }
}

impl PluginMetadataPort for ManagedEchoHost {
    fn resolve_action(
        &self,
        plugin_id: &str,
        plugin_version: &str,
        action: &str,
    ) -> Result<Option<PluginActionMetadata>> {
        assert_eq!(
            (plugin_id, plugin_version, action),
            ("shell", "0.1.0", "echo")
        );
        Ok(Some(PluginActionMetadata {
            provider_kind: ProviderKind::Local,
            secret_inputs: Vec::new(),
        }))
    }

    fn resolve_network_origin(&self, _: &str, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

impl PluginVerificationPort for ManagedEchoHost {
    fn verify_plugin_digest(&self, home: &Path, lock: &AssetLock) -> Result<()> {
        let plugin = home.join("plugins").join(&lock.ref_id).join("0.1.0");
        assert_eq!(transist_plugins::plugin_dir_sha256(&plugin)?, lock.sha256);
        Ok(())
    }
}

impl PromptFilePort for ManagedEchoHost {
    fn resolve_prompt_file(
        &self,
        _: &str,
        _: Option<&Path>,
        _: &str,
    ) -> Result<PromptFileReference> {
        bail!("fixture does not use prompt files")
    }
}

impl HomeSettingsPort for ManagedEchoHost {
    fn load_settings(&self, home: &Path) -> Result<HomeSettings> {
        transist_compiler::settings::load_home_settings(home)
    }
}

fn stage_file(dir: &str, name: &str, payload: &str) -> Result<FileRef> {
    let path = Path::new(dir).join(name);
    fs::write(&path, payload)?;
    Ok(FileRef {
        path: path.display().to_string(),
        sha256: hex::encode(Sha256::digest(payload.as_bytes())),
        bytes: payload.len() as u64,
    })
}

fn run_managed_echo(repo: &Path, return_host_error: bool) {
    init_repo(repo);
    install_shell_plugin(repo);
    let home = transist::repo_local_home_dir(repo);
    let context = TransistContext::repo_local(repo);
    let flow = write_flow(
        repo,
        "managed.flow.yaml",
        &format!(
            r#"
schema: transist.flow.v1
id: managed_redaction
version: v1
plugins:
  shell: 0.1.0
workspace:
  path: {}
  access: read_only
steps:
  - id: invoke
    uses: process:shell/echo
    with:
      args: [managed]
    network:
      mode: managed
      allow_hosts: [api.example.test]
      allow_ports: [8443]
      tls_required: true
"#,
            repo.display()
        ),
    );
    let compiled = context
        .compile_flow_file(&flow)
        .expect("compile managed flow");
    let recipe: Recipe =
        yaml_serde::from_slice(&fs::read(compiled).expect("read recipe")).expect("parse recipe");
    let host = Arc::new(ManagedEchoHost {
        return_host_error,
        credentials: Mutex::new(None),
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
            capabilities: Some(bound.recipe.capabilities[STEP].iter().cloned().collect()),
            enforce_capabilities: true,
            ..Default::default()
        },
        Default::default(),
    );
    let config = LocalStorageConfig::new(home.as_path());
    let owner = transist::runtime_owner_identity().expect("runtime owner");
    let kernel = RuntimeKernel::new(RuntimeServices::new(RuntimeServiceParts {
        execution: host.clone(),
        artifacts: Arc::new(LocalArtifactStore::new(config.clone())),
        run_store: Arc::new(LocalRunStore::new(config.clone())),
        lease: shared_lease_store(home.as_path(), owner.clone()),
        control: Arc::new(LocalControlRequestStore::new(home.as_path(), Some(owner))),
        clock: Arc::new(LocalClock),
        ids: Arc::new(LocalIdGenerator),
        events: Arc::new(LocalEventSink::new(config)),
        policy: Arc::new(policy),
        preflight: host.clone(),
        secrets: Arc::new(EnvSecretProvider),
        plugin_verifier: host.clone(),
        plugin_metadata: host.clone(),
        prompt_files: host.clone(),
        home_settings: host.clone(),
        telemetry: Arc::new(NoopTelemetry),
    }));
    let report = kernel
        .execute_recipe(repo, &home, &recipe, Some(RUN))
        .expect("run managed fixture");
    assert_eq!(report.status.as_str(), "failed");
    let credentials = host
        .credentials
        .lock()
        .unwrap()
        .take()
        .expect("managed dispatch");

    let export = context
        .run_evidence_export(RUN)
        .expect("export run evidence");
    let summary = export
        .managed_egress_summary
        .as_ref()
        .expect("managed attempt");
    assert_eq!(summary.attempts.len(), 1);
    if !return_host_error {
        let details = summary.attempts[0].diagnostics.as_ref().unwrap();
        assert_eq!(details.omitted, 1);
        assert!(details.denied_by_pair.is_empty());
    }
    assert_eq!(
        summary.total_connections.is_none(),
        return_host_error,
        "{summary:?}"
    );
    let export_json = serde_json::to_string(&export).expect("serialize evidence export");
    for credential in credentials {
        assert_no_secret_variants(&home, &credential);
        assert!(
            !export_json.contains(&credential),
            "credential leaked in export"
        );
    }
}

#[test]
fn managed_result_redacts_proxy_credentials_before_promotion_and_persistence() {
    let repo = tempfile::tempdir().expect("tempdir");
    run_managed_echo(repo.path(), false);
    let execution = read_execution(repo.path(), RUN, STEP, 1);
    let state = read_state(repo.path(), RUN);
    assert_eq!(
        execution["result"]["stdout"], REDACTED,
        "{}",
        execution["result"]["error"]
    );
    assert_eq!(execution["result"]["stderr"], REDACTED);
    assert_eq!(execution["result"]["error"]["message"], REDACTED);
    assert_eq!(state["steps"][STEP]["last_result"]["stdout"], REDACTED);
    assert_eq!(
        state["steps"][STEP]["last_result"]["error"]["message"],
        REDACTED
    );

    let events = read_events(repo.path(), RUN);
    let diagnostic = events
        .iter()
        .find(|event| {
            event["kind"] == "filesystem_policy.sandbox_failed" && event["step_id"] == STEP
        })
        .expect("sandbox diagnostic event");
    assert_eq!(diagnostic["payload"]["message"], REDACTED);

    let root = run_root(repo.path(), RUN).join("artifacts/invoke/execution_001");
    for (family, relative_path) in [
        ("artifacts", "artifacts/echo.txt"),
        ("evidence", "evidence/echo.log"),
    ] {
        assert_eq!(
            fs::read_to_string(root.join(relative_path)).expect("promoted file"),
            REDACTED
        );
        assert_eq!(
            execution["result"][family][0]["sha256"],
            hex::encode(Sha256::digest(REDACTED.as_bytes()))
        );
    }
    let runtime = read_json(&root.join("evidence/transist_runtime_invoke_evidence.json"));
    assert_eq!(runtime["error"]["message"], REDACTED);
    assert_eq!(runtime["managed_egress"]["complete"], true);
}

#[test]
fn managed_host_error_redacts_proxy_credentials_and_discards_staged_files() {
    let repo = tempfile::tempdir().expect("tempdir");
    run_managed_echo(repo.path(), true);
    let message = format!("managed host error: {REDACTED}");
    let execution = read_execution(repo.path(), RUN, STEP, 1);
    let state = read_state(repo.path(), RUN);
    assert_eq!(execution["result"]["error"]["message"], message);
    assert_eq!(execution["result"]["stderr"], message);
    assert_eq!(
        state["steps"][STEP]["last_result"]["error"]["message"],
        message
    );
    let root = run_root(repo.path(), RUN).join("artifacts/invoke/execution_001");
    assert!(!root.join("artifacts/echo.txt").exists());
    assert!(!root.join("evidence/echo.log").exists());
}
