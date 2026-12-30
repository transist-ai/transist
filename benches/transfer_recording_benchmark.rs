// SPDX-License-Identifier: MPL-2.0
//! Fixed-count offline transfer measurements. See docs/developer/benchmarks.md.

use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use transist::{RuntimeOperatingMode, TransistContext};
use transist_core::ports::{
    ExecutionCancelRequest, ExecutionCancelResult, ExecutionInvocation, ExecutionPort,
    HomeSettingsPort, PluginActionMetadata, PluginMetadataPort, PluginVerificationPort,
    PreflightInvocation, PreflightPort, PromptFilePort, PromptFileReference,
};
use transist_core::{
    AssetLock, KernelRunStatus, NoopTelemetry, PreflightCheck, RuntimeKernel, RuntimeServiceParts,
    RuntimeServices,
};
use transist_policy::StaticPolicy;
use transist_protocol::{
    AdapterCapabilities, ExecutionResult, HomeSettings, InvokeTiming, ProviderKind, Recipe,
    TEP_INVOKE_RESULT_TYPE_V1, TEP_PROTOCOL_VERSION_V1,
};
use transist_storage_local::{
    EnvSecretProvider, LocalArtifactStore, LocalClock, LocalControlRequestStore, LocalEventSink,
    LocalIdGenerator, LocalRunStore, LocalStorageConfig, shared_lease_store,
};

const RUN: &str = "bench";
const SAMPLES: usize = 5;

fn main() -> Result<()> {
    // Cargo adds --bench for `cargo bench`, but not `cargo test --all-targets`.
    let mut bench = false;
    let mut size = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--bench" => bench = true,
            "10" | "100" | "1000" => size = Some(arg.parse::<u32>()?),
            _ => bail!("expected an optional dispatch count: 10, 100 or 1000"),
        }
    }
    let sizes: &[u32] = if bench { &[10, 100, 1000] } else { &[2] };
    for &count in sizes {
        if size.is_some_and(|selected| selected != count) {
            continue;
        }
        for provider in [ProviderKind::Local, ProviderKind::External] {
            let warmup = measure(provider, count)?;
            if !bench {
                println!("{warmup}");
                continue;
            }
            for sample in 1..=SAMPLES {
                let mut row = measure(provider, count)?;
                row["sample"] = json!(sample);
                println!("{row}");
            }
        }
    }
    Ok(())
}

fn measure(provider: ProviderKind, count: u32) -> Result<Value> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let home = root.join("home");
    let workspace = root.join("workspace");
    fs::create_dir(&workspace)?;
    transist::init_home_dir_with_mode(&home, RuntimeOperatingMode::Standalone)?;
    let context = TransistContext::with_home(&workspace, &home);
    let recipe = fixture(&context, &workspace, provider, count)?;
    let kernel = kernel(&home, provider)?;

    let start = Instant::now();
    let summary = kernel.execute_recipe(&workspace, &home, &recipe, Some(RUN))?;
    let elapsed = start.elapsed();

    ensure!(summary.status == KernelRunStatus::Success, "{summary:?}");
    let run = context.run_root(RUN)?;
    let state: Value = serde_json::from_slice(&fs::read(run.join("state.json"))?)?;
    let provenance = fs::read(run.join("provenance.json"))?;
    let ledger: Value = serde_json::from_slice(&provenance)?;
    let mut usage = Usage::default();
    usage.visit(&run)?;
    let expected = if provider.is_external() { count } else { 0 };
    ensure!(state["steps"]["emit"]["executions"] == count);
    ensure!(state["transfer_recording"] == "always");
    ensure!(ledger["transfer_recording"] == "always");
    ensure!(ledger["external_transfer_summary"]["count"] == expected);
    ensure!(usage.transfers == expected);
    Ok(json!({
        "provider": provider.as_str(), "dispatches": count,
        "seconds": elapsed.as_secs_f64(), "logical_bytes": usage.logical,
        "allocated_bytes": usage.allocated, "transfer_files": usage.transfers,
        "provenance_bytes": provenance.len(),
    }))
}

#[derive(Default)]
struct Usage {
    logical: u64,
    allocated: u64,
    transfers: u32,
}

impl Usage {
    fn visit(&mut self, path: &Path) -> Result<()> {
        let metadata = path.symlink_metadata()?;
        self.allocated += metadata.blocks() * 512;
        if metadata.is_dir() {
            for entry in fs::read_dir(path)? {
                self.visit(&entry?.path())?;
            }
        } else if metadata.is_file() {
            self.logical += metadata.len();
            if path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|name| {
                    name.starts_with("transist_external_transfer_") && name.ends_with(".json")
                })
            {
                self.transfers += 1;
            }
        }
        Ok(())
    }
}

fn fixture(
    context: &TransistContext,
    workspace: &Path,
    provider: ProviderKind,
    count: u32,
) -> Result<Recipe> {
    let plugin = workspace.join("plugin");
    fs::create_dir(&plugin)?;
    fs::write(plugin.join("schema.json"), "{}")?;
    fs::write(plugin.join("stub"), "#!/bin/sh\nexit 1\n")?;
    fs::set_permissions(plugin.join("stub"), fs::Permissions::from_mode(0o755))?;
    let manifest = plugin.join("plugin.yaml");
    fs::write(
        &manifest,
        format!(
            r#"schema: transist.plugin.v1
id: bench.process
version: 1.0.0
adapter: process
default_provider_kind: {provider}
entrypoint: {{type: process, command: stub}}
package:
  files: [stub, schema.json]
actions:
  - name: emit
    input_schema: schema.json
    output_schema: schema.json
    bindings: {{}}
capabilities:
  supports_cancel: false
  supports_health: false
  supports_artifact_hints: false
  supports_evidence_hints: false
"#
        ),
    )?;
    context.install_plugin_file(&manifest)?;
    let flow = workspace.join("cost.yaml");
    // The final wrapper execution exits without entering the body.
    fs::write(
        &flow,
        format!(
            r#"schema: transist.flow.v1
id: cost
version: v1
plugins: {{bench.process: 1.0.0}}
network: {{mode: none}}
steps:
  - id: repeat
    control: control.noop
    loop:
      body: [{{ref: emit}}]
      while: 'true'
      max_iters: {}
      max_duration: 1h
  - id: emit
    uses: process:bench.process/emit
    with: {{args: [hello]}}
  - id: finish
    control: control.finish
"#,
            count + 1
        ),
    )?;
    Ok(yaml_serde::from_slice(&fs::read(
        context.compile_flow_file(&flow)?,
    )?)?)
}

fn kernel(home: &Path, provider: ProviderKind) -> Result<RuntimeKernel> {
    let host = Arc::new(OfflineHost(provider));
    let config = LocalStorageConfig::new(home);
    let owner = transist::runtime_owner_identity()?;
    Ok(RuntimeKernel::new(RuntimeServices::new(
        RuntimeServiceParts {
            execution: host.clone(),
            artifacts: Arc::new(LocalArtifactStore::new(config.clone())),
            run_store: Arc::new(LocalRunStore::new(config.clone())),
            lease: shared_lease_store(home, owner.clone()),
            control: Arc::new(LocalControlRequestStore::new(home, Some(owner))),
            clock: Arc::new(LocalClock),
            ids: Arc::new(LocalIdGenerator),
            events: Arc::new(LocalEventSink::new(config)),
            policy: Arc::new(StaticPolicy::permissive()),
            preflight: host.clone(),
            secrets: Arc::new(EnvSecretProvider),
            plugin_verifier: host.clone(),
            plugin_metadata: host.clone(),
            prompt_files: host.clone(),
            home_settings: host,
            telemetry: Arc::new(NoopTelemetry),
        },
    )))
}

struct OfflineHost(ProviderKind);

impl ExecutionPort for OfflineHost {
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            actions: vec!["emit".into()],
            supports_cancel: None,
            supports_health: None,
        }
    }

    fn execute_step(&self, invocation: &ExecutionInvocation) -> Result<ExecutionResult> {
        let request = &invocation.request;
        ensure!(request.metadata["provider_kind"] == self.0.as_str());
        Ok(ExecutionResult {
            message_type: TEP_INVOKE_RESULT_TYPE_V1.into(),
            protocol_version: TEP_PROTOCOL_VERSION_V1.into(),
            invoke_id: request.invoke_id.clone(),
            run_id: request.run_id.clone(),
            step_id: request.step.id.clone(),
            execution: request.step.execution,
            status: "success".into(),
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            timing: InvokeTiming {
                started_at: "0".into(),
                finished_at: "0".into(),
                duration_ms: 0,
            },
            artifacts: Vec::new(),
            evidence: Vec::new(),
            metrics: Default::default(),
            output: json!({}),
            metrics_validation_errors: 0,
            usage: None,
            error: None,
        })
    }

    fn cancel_step(&self, _: &ExecutionCancelRequest) -> Result<ExecutionCancelResult> {
        bail!("unexpected cancellation")
    }
}

impl PreflightPort for OfflineHost {
    fn preflight_steps(&self, _: &[PreflightInvocation]) -> Result<Vec<PreflightCheck>> {
        Ok(Vec::new())
    }
}

impl PluginMetadataPort for OfflineHost {
    fn resolve_action(
        &self,
        plugin: &str,
        version: &str,
        action: &str,
    ) -> Result<Option<PluginActionMetadata>> {
        ensure!((plugin, version, action) == ("bench.process", "1.0.0", "emit"));
        Ok(Some(PluginActionMetadata {
            provider_kind: self.0,
            secret_inputs: Vec::new(),
        }))
    }

    fn resolve_network_origin(&self, _: &str, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

impl PluginVerificationPort for OfflineHost {
    fn verify_plugin_digest(&self, home: &Path, lock: &AssetLock) -> Result<()> {
        let plugin = home.join("plugins").join(&lock.ref_id).join("1.0.0");
        ensure!(transist_plugins::plugin_dir_sha256(&plugin)? == lock.sha256);
        Ok(())
    }
}

impl PromptFilePort for OfflineHost {
    fn resolve_prompt_file(
        &self,
        _: &str,
        _: Option<&Path>,
        _: &str,
    ) -> Result<PromptFileReference> {
        bail!("unexpected prompt")
    }
}

impl HomeSettingsPort for OfflineHost {
    fn load_settings(&self, home: &Path) -> Result<HomeSettings> {
        transist_compiler::settings::load_home_settings(home)
    }
}
