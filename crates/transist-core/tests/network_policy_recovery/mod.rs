// SPDX-License-Identifier: MPL-2.0
use super::*;
use transist_core::{CleanupPhaseState, KernelRunRecoveryState};
use transist_protocol::{
    CanonicalErrorCode, CleanupTrigger, NetworkAccessMode, NetworkPolicySource, RecipeCleanupStep,
};

const UNSUPPORTED: &str = "network_allowlist_unsupported";

#[derive(Default)]
struct CountingSecrets(AtomicUsize);

impl SecretProviderPort for CountingSecrets {
    fn get_secret(&self, name: &str) -> Result<Option<String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        StaticSecrets.get_secret(name)
    }

    fn has_secret(&self, name: &str) -> Result<bool> {
        StaticSecrets.has_secret(name)
    }
}

struct RecoveryFixture {
    workspace: tempfile::TempDir,
    home: tempfile::TempDir,
    store: Arc<MemoryRunStore>,
    execution: Arc<RecordingExecution>,
    preflight: Arc<RecordingPreflight>,
    secrets: Arc<CountingSecrets>,
    kernel: RuntimeKernel,
}

impl RecoveryFixture {
    fn new() -> Self {
        let workspace = tempfile::tempdir().expect("workspace");
        let home = tempfile::tempdir().expect("home");
        let store = Arc::new(MemoryRunStore::default());
        let execution = Arc::new(RecordingExecution::default());
        let preflight = Arc::new(RecordingPreflight::default());
        let secrets = Arc::new(CountingSecrets::default());
        let kernel = RuntimeKernel::new(RuntimeServices::new(RuntimeServiceParts {
            execution: execution.clone(),
            artifacts: Arc::new(RunOwnedArtifacts {
                home_dir: home.path().to_path_buf(),
            }),
            run_store: store.clone(),
            lease: Arc::new(NoopLease::default()),
            control: Arc::new(NoopControlRequests),
            clock: Arc::new(FixedClock),
            ids: Arc::new(FixedIds),
            events: Arc::new(RecordingEvents::default()),
            policy: Arc::new(AllowPolicy),
            preflight: preflight.clone(),
            secrets: secrets.clone(),
            plugin_verifier: Arc::new(AllowPluginVerification),
            plugin_metadata: Arc::new(LocalNetworkPluginMetadata),
            prompt_files: Arc::new(TestPromptFiles),
            home_settings: Arc::new(DefaultHomeSettings),
            telemetry: Arc::new(NoopTelemetry::default()),
        }));
        let fixture = Self {
            workspace,
            home,
            store,
            execution,
            preflight,
            secrets,
            kernel,
        };
        fixture.set_default("any");
        fixture
    }

    fn set_default(&self, mode: &str) {
        std::fs::write(
            self.home.path().join("settings.yaml"),
            format!("network_policy:\n  mode: {mode}\n"),
        )
        .expect("write network default");
    }

    fn start(&self, definition: &Recipe, run_id: &str) {
        self.kernel
            .start_recipe_with_trust(
                self.workspace.path(),
                self.home.path(),
                definition,
                Some(run_id),
                BTreeMap::new(),
                false,
                None,
                true,
            )
            .expect("seed run with a supported policy");
    }

    fn seed_legacy_allowlist(
        &self,
        run_id: &str,
        child_step: Option<&str>,
        step_ids: &[&str],
    ) -> String {
        let bytes = self.store.load_recipe_snapshot(run_id).unwrap();
        let mut pinned: Recipe = yaml_serde::from_str(&bytes).unwrap();
        let target = if let Some(child_step) = child_step {
            let step = pinned
                .steps
                .iter_mut()
                .find(|step| step.id == child_step)
                .unwrap();
            let StepExecutionDescriptor::Subflow { recipe } = &mut step.execution else {
                panic!("fixture step must contain an embedded recipe");
            };
            recipe.as_mut()
        } else {
            &mut pinned
        };
        assert!(target.capabilities_persisted);
        for id in step_ids {
            let step = target
                .steps
                .iter_mut()
                .chain(target.cleanup.iter_mut().map(|cleanup| &mut cleanup.step))
                .find(|step| step.id == *id)
                .expect("step to pin");
            assert_eq!(step.effective_network_policy.mode, NetworkAccessMode::Any);
            assert_eq!(
                step.effective_network_policy_source,
                Some(NetworkPolicySource::Global)
            );
            // Both modes gave the same historical requests: loopback for the
            // pinned local provider, and no origins for the unversioned action.
            step.effective_network_policy.mode = NetworkAccessMode::Allowlist;
        }
        let mut record = self.store.load_run(run_id).unwrap().unwrap();
        record.recipe_snapshot.as_mut().unwrap().sha256 = recipe_snapshot_sha(&pinned);
        self.store.inject_record(record);
        self.store.inject_recipe_snapshot(run_id, &pinned);
        self.store.load_recipe_snapshot(run_id).unwrap()
    }
}

fn local_step(id: &str, adapter: AdapterKind) -> RecipeStep {
    let mut step = invoke_external_step(id, adapter, "fixture", "echo", BTreeMap::new());
    let StepExecutionDescriptor::Invoke { plugin_version, .. } = &mut step.execution else {
        unreachable!("fixture is an invoke");
    };
    *plugin_version = Some("1.0.0".to_string());
    step
}

fn assert_network_blocker(checks: &[PreflightCheck], step_id: &str, adapter: AdapterKind) {
    let failed = checks
        .iter()
        .filter(|check| check.status == PreflightStatus::Failed)
        .collect::<Vec<_>>();
    assert_eq!(failed.len(), 1, "{checks:?}");
    assert_eq!(failed[0].kind, UNSUPPORTED);
    assert_eq!(failed[0].step_ids, [step_id]);
    assert_eq!(failed[0].adapter_kind.as_deref(), Some(adapter.as_str()));
}

fn execution_bytes(store: &MemoryRunStore, run_id: &str, step_id: &str) -> Vec<u8> {
    let execution = store
        .step_executions()
        .into_iter()
        .find(|entry| {
            entry["run_id"] == run_id && entry["step_id"] == step_id && entry["execution"] == 1
        })
        .expect("committed execution exists");
    serde_json::to_vec(&execution).expect("serialize committed execution")
}

#[test]
fn network_policy_recovery_blocks_pending_start_after_global_default_changes() {
    let fixture = RecoveryFixture::new();
    let run_id = "pending";
    let definition = recipe(
        "legacy_start",
        vec![local_step("work", AdapterKind::Mcp)],
        None,
    );
    fixture.start(&definition, run_id);
    let pinned = fixture.seed_legacy_allowlist(run_id, None, &["work"]);
    fixture.set_default("none");
    fixture.preflight.invocations.lock().unwrap().clear();

    let report = fixture
        .kernel
        .preflight_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("inspect pending work");
    assert_eq!(report.status, PreflightStatus::Failed);
    assert_network_blocker(&report.checks, "work", AdapterKind::Mcp);
    let summary = fixture
        .kernel
        .run_started_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("blocked run reports its terminal status");
    assert_eq!(summary.status, KernelRunStatus::Failed);
    assert_eq!(summary.steps[0].executions, 0);
    assert!(fixture.preflight.invocations().is_empty());
    assert!(fixture.execution.invocations().is_empty());
    assert_eq!(fixture.store.load_recipe_snapshot(run_id).unwrap(), pinned);
}

#[test]
fn network_policy_recovery_refuses_child_birth_from_existing_parent() {
    let fixture = RecoveryFixture::new();
    let run_id = "legacy-parent";
    let mut child = recipe(
        "child",
        vec![local_step("work", AdapterKind::Process)],
        None,
    );
    child.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Failed],
        step: local_step("teardown", AdapterKind::Mcp),
    });
    let definition = recipe("legacy_parent", vec![subflow_step("nested", child)], None);
    fixture.start(&definition, run_id);
    let pinned = fixture.seed_legacy_allowlist(run_id, Some("nested"), &["teardown"]);
    fixture.set_default("none");
    fixture.preflight.invocations.lock().unwrap().clear();
    let report = fixture
        .kernel
        .preflight_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("inspect unstarted child");
    assert_eq!(report.status, PreflightStatus::Failed);
    assert_network_blocker(&report.checks, "nested/teardown", AdapterKind::Mcp);

    let summary = fixture
        .kernel
        .run_started_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("parent reports the failed subflow");
    assert_eq!(summary.status, KernelRunStatus::Failed);
    assert_eq!(summary.steps[0].executions, 0);
    assert!(fixture.preflight.invocations().is_empty());
    assert_eq!(fixture.store.runs.lock().unwrap().len(), 1);
    assert_eq!(fixture.store.recipes.lock().unwrap().len(), 1);
    assert_eq!(fixture.store.load_recipe_snapshot(run_id).unwrap(), pinned);
    assert!(fixture.execution.invocations().is_empty());
}

#[test]
fn network_policy_recovery_resume_skips_committed_work_and_replay_refuses_birth() {
    let fixture = RecoveryFixture::new();
    let run_id = "retry-source";
    let definition = recipe(
        "legacy_retry",
        vec![
            local_step("committed", AdapterKind::Process),
            local_step("retry", AdapterKind::Mcp),
        ],
        None,
    );
    fixture.start(&definition, run_id);
    fixture.execution.plan_result(
        run_id,
        "retry",
        1,
        failed_result(run_id, "retry", 1, "boom"),
    );
    let initial = fixture
        .kernel
        .run_started_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("commit old run history");
    assert_eq!(initial.status, KernelRunStatus::Failed);
    let committed = execution_bytes(&fixture.store, run_id, "committed");
    let failed = execution_bytes(&fixture.store, run_id, "retry");
    let pinned = fixture.seed_legacy_allowlist(run_id, None, &["committed", "retry"]);
    fixture.set_default("none");
    fixture.execution.clear_invocations();
    fixture.preflight.invocations.lock().unwrap().clear();

    let resumed = fixture
        .kernel
        .resume_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("resume reports the blocked retry");
    assert_eq!(resumed.status, KernelRunStatus::Failed);
    let record = fixture.store.load_run(run_id).unwrap().unwrap();
    assert_eq!(record.resume_count, 1);
    assert_network_blocker(
        &record.preflight.expect("resume preflight").checks,
        "retry",
        AdapterKind::Mcp,
    );

    let error = fixture
        .kernel
        .replay_run(
            fixture.workspace.path(),
            fixture.home.path(),
            run_id,
            Some("replay"),
        )
        .expect_err("replay cannot create a new run with the pinned allowlist");
    assert!(format!("{error:#}").contains(UNSUPPORTED));
    assert!(!fixture.store.has_run("replay"));
    assert!(!fixture.store.recipes.lock().unwrap().contains_key("replay"));
    assert_eq!(fixture.store.load_recipe_snapshot(run_id).unwrap(), pinned);
    let inspected = fixture
        .store
        .load_step_execution(run_id, "committed", 1)
        .expect("inspect old history")
        .expect("committed execution");
    assert_eq!(inspected.result.unwrap().status, "success");
    assert_eq!(
        execution_bytes(&fixture.store, run_id, "committed"),
        committed
    );
    assert_eq!(execution_bytes(&fixture.store, run_id, "retry"), failed);
    assert_eq!(fixture.store.step_executions().len(), 2);
    assert!(fixture.preflight.invocations().is_empty());
    assert!(fixture.execution.invocations().is_empty());
}

#[test]
fn network_policy_recovery_blocks_matching_automatic_and_manual_cleanup() {
    let fixture = RecoveryFixture::new();
    let run_id = "cleanup-source";
    let mut definition = recipe(
        "legacy_cleanup",
        vec![local_step("work", AdapterKind::Process)],
        None,
    );
    definition.cleanup = vec![
        RecipeCleanupStep {
            when: vec![CleanupTrigger::Failed],
            step: local_step("teardown", AdapterKind::Mcp),
        },
        RecipeCleanupStep {
            when: vec![CleanupTrigger::Success],
            step: local_step("other_trigger", AdapterKind::Process),
        },
    ];
    fixture.start(&definition, run_id);
    let pinned = fixture.seed_legacy_allowlist(run_id, None, &["teardown", "other_trigger"]);
    fixture.set_default("none");
    fixture.preflight.invocations.lock().unwrap().clear();
    fixture
        .execution
        .plan_result(run_id, "work", 1, failed_result(run_id, "work", 1, "boom"));

    let summary = fixture
        .kernel
        .run_started_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("primary outcome remains available after automatic cleanup");
    assert_eq!(summary.status, KernelRunStatus::Failed);
    let assert_cleanup_blocked = || {
        let record = fixture.store.load_run(run_id).unwrap().unwrap();
        assert_eq!(
            record.recovery_state,
            Some(KernelRunRecoveryState::CleanupRequired)
        );
        let cleanup = record.cleanup.expect("cleanup state");
        assert_eq!(cleanup.trigger, CleanupTrigger::Failed);
        assert_eq!(cleanup.state, CleanupPhaseState::Failed);
        assert_network_blocker(
            &cleanup.preflight.expect("cleanup preflight").checks,
            "teardown",
            AdapterKind::Mcp,
        );
        assert_eq!(cleanup.steps["teardown"].executions, 0);
        assert!(!cleanup.steps.contains_key("other_trigger"));
    };
    assert_cleanup_blocked();
    let original = execution_bytes(&fixture.store, run_id, "work");
    let error = fixture
        .kernel
        .cleanup_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect_err("manual cleanup must not run the blocked teardown");
    assert!(error.to_string().contains("cleanup"));
    assert_cleanup_blocked();
    assert_eq!(fixture.store.load_recipe_snapshot(run_id).unwrap(), pinned);
    assert_eq!(execution_bytes(&fixture.store, run_id, "work"), original);
    assert_eq!(fixture.store.step_executions().len(), 1);
    assert_eq!(fixture.execution.invocations().len(), 1);
    let probes = fixture.preflight.invocations();
    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0].request.step.id, "work");
}

#[test]
fn network_policy_recovery_stale_passing_preflight_cannot_dispatch_or_read_secrets() {
    let fixture = RecoveryFixture::new();
    let run_id = "stale";
    let definition = recipe(
        "legacy_prepared",
        vec![invoke_step_with(
            "work",
            BTreeMap::from([(
                "secret_refs".to_string(),
                KernelValue::Array(vec![KernelValue::String("API_TOKEN".to_string())]),
            )]),
        )],
        None,
    );
    let (_, report) = fixture
        .kernel
        .prepare_recipe_with_trust(
            fixture.workspace.path(),
            fixture.home.path(),
            &definition,
            Some(run_id),
            BTreeMap::new(),
            true,
            Some(allowed_trust_decision(run_id, "legacy_prepared", "v1")),
            false,
        )
        .expect("store passing preflight evidence");
    assert_eq!(report.status, PreflightStatus::Passed);
    let pinned = fixture.seed_legacy_allowlist(run_id, None, &["work"]);
    fixture.set_default("none");
    fixture.preflight.invocations.lock().unwrap().clear();

    let summary = fixture
        .kernel
        .run_prepared_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("late policy denial is a failed step");
    assert_eq!(summary.status, KernelRunStatus::Failed);
    let record = fixture
        .store
        .load_step_execution(run_id, "work", 1)
        .unwrap()
        .unwrap();
    assert!(record.request.is_none());
    let result = record.result.expect("denial result");
    let error = result.error.expect("typed policy denial");
    assert_eq!(error.code, CanonicalErrorCode::PolicyDenied);
    assert!(error.message.contains(UNSUPPORTED), "{error:?}");
    assert!(
        result
            .evidence
            .iter()
            .all(|item| !item.path.contains("transist_external_transfer"))
    );
    assert!(
        !fixture
            .home
            .path()
            .join("runs/run_stale/artifacts/work/execution_001/evidence/transist_external_transfer_1.json")
            .exists()
    );
    assert_eq!(fixture.secrets.0.load(Ordering::SeqCst), 0);
    assert!(fixture.execution.invocations().is_empty());
    assert!(fixture.preflight.invocations().is_empty());
    assert_eq!(fixture.store.load_recipe_snapshot(run_id).unwrap(), pinned);
}

#[test]
fn network_policy_recovery_pinned_none_survives_global_allowlist_drift() {
    let fixture = RecoveryFixture::new();
    let run_id = "pinned-none";
    fixture.set_default("none");
    let definition = recipe(
        "legacy_none",
        vec![local_step("work", AdapterKind::Process)],
        None,
    );
    fixture.start(&definition, run_id);
    let pinned = fixture.store.load_recipe_snapshot(run_id).unwrap();
    fixture.set_default("allowlist");

    let report = fixture
        .kernel
        .preflight_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("preflight pinned none");
    assert_eq!(report.status, PreflightStatus::Passed);
    let summary = fixture
        .kernel
        .run_started_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("start pinned none");
    assert_eq!(summary.status, KernelRunStatus::Success);
    let replayed = fixture
        .kernel
        .replay_run(
            fixture.workspace.path(),
            fixture.home.path(),
            run_id,
            Some("none-replay"),
        )
        .expect("replay pinned none");
    assert_eq!(replayed.status, KernelRunStatus::Success);
    let invocations = fixture.execution.invocations();
    assert_eq!(invocations.len(), 2);
    for invocation in invocations {
        assert_eq!(invocation.request.policy["network"]["mode"], "none");
        assert_eq!(invocation.request.policy["network"]["source"], "global");
    }
    assert_eq!(fixture.store.load_recipe_snapshot(run_id).unwrap(), pinned);
}
