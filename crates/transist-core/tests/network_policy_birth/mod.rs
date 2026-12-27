// SPDX-License-Identifier: MPL-2.0
use super::*;
use transist_core::ports::PluginSecretInput;
use transist_protocol::{
    CapabilityName, CapabilityRequest, CleanupTrigger, NetworkAccessMode, NetworkPolicy,
    NetworkPolicySource, ProviderKind, RecipeCleanupStep,
};

mod managed_evidence;

const UNSUPPORTED: &str = "network_allowlist_unsupported";

fn write_network_default(home: &Path, mode: &str) {
    std::fs::write(
        home.join("settings.yaml"),
        format!("network_policy:\n  mode: {mode}\n"),
    )
    .expect("write network default");
}

#[test]
fn network_policy_birth_rejects_global_allowlist_for_local_adapters() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    write_network_default(home.path(), "allowlist");

    for (provider, metadata, version) in [
        (
            "local",
            Arc::new(LocalNetworkPluginMetadata) as Arc<dyn PluginMetadataPort>,
            Some("1.0.0"),
        ),
        ("external", Arc::new(TestPluginMetadata), Some("1.0.0")),
        (
            "missing version",
            Arc::new(LocalNetworkPluginMetadata),
            None,
        ),
    ] {
        let execution = Arc::new(RecordingExecution::default());
        let preflight = Arc::new(RecordingPreflight::default());
        let store = Arc::new(MemoryRunStore::default());
        let events = Arc::new(RecordingEvents::default());
        let kernel = test_kernel_with_policy_control_preflight_and_plugin_metadata(
            execution.clone(),
            store.clone(),
            events.clone(),
            Arc::new(AllowPolicy),
            Arc::new(NoopControlRequests),
            preflight.clone(),
            metadata,
        );

        for adapter in [AdapterKind::Process, AdapterKind::Mcp] {
            for local_only in [false, true] {
                let mut step =
                    invoke_external_step("blocked", adapter, "fixture", "echo", BTreeMap::new());
                let StepExecutionDescriptor::Invoke { plugin_version, .. } = &mut step.execution
                else {
                    unreachable!("fixture is an invoke");
                };
                *plugin_version = version.map(str::to_string);
                let definition = recipe("network_birth", vec![step], None);
                let error = kernel
                    .start_recipe_with_trust(
                        workspace.path(),
                        home.path(),
                        &definition,
                        Some("denied"),
                        BTreeMap::new(),
                        false,
                        None,
                        local_only,
                    )
                    .expect_err("direct kernel birth must reject the resolved allowlist");
                let message = format!("{error:#}");
                assert!(
                    message.contains(UNSUPPORTED) && message.contains("blocked"),
                    "{adapter}, {provider}, local_only={local_only}: {message}"
                );
            }
        }

        assert!(store.runs.lock().unwrap().is_empty());
        assert!(store.recipes.lock().unwrap().is_empty());
        assert!(events.snapshot().is_empty());
        assert!(execution.invocations().is_empty());
        assert!(preflight.invocations().is_empty());
    }
}

#[test]
fn network_policy_birth_rejects_allowlist_in_embedded_cleanup() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    write_network_default(home.path(), "allowlist");
    let store = Arc::new(MemoryRunStore::default());
    let kernel = test_kernel(
        Arc::new(RecordingExecution::default()),
        store.clone(),
        Arc::new(RecordingEvents::default()),
    );
    let http = invoke_external_step(
        "http",
        AdapterKind::Http,
        "fixture",
        "echo",
        BTreeMap::new(),
    );
    let mut child = recipe("child", vec![http.clone()], None);
    child.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Failed],
        step: invoke_step("teardown"),
    });
    let mut definition = recipe("parent", vec![http, subflow_step("nested", child)], None);
    let mut outer_cleanup = invoke_external_step(
        "root_teardown",
        AdapterKind::Mcp,
        "fixture",
        "echo",
        BTreeMap::new(),
    );
    outer_cleanup.network_policy = Some(NetworkPolicy {
        mode: NetworkAccessMode::Allowlist,
        ..NetworkPolicy::default()
    });
    definition.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Success],
        step: outer_cleanup,
    });

    let bound = transist_core::bind_and_materialize_recipe(
        home.path(),
        workspace.path(),
        &definition,
        BTreeMap::new(),
        false,
        &DefaultHomeSettings,
        &TestPluginMetadata,
    )
    .expect("materialize network policies before validation");
    let violations = transist_core::network_policy_violations(&bound.recipe);
    let sites = violations
        .iter()
        .map(|violation| {
            (
                violation.step_path.as_str(),
                violation.adapter,
                violation.source,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sites,
        [
            (
                "nested/teardown",
                AdapterKind::Process,
                NetworkPolicySource::Global,
            ),
            ("root_teardown", AdapterKind::Mcp, NetworkPolicySource::Step),
        ]
    );

    let error = kernel
        .start_recipe(
            workspace.path(),
            home.path(),
            &definition,
            Some("parent-run"),
            BTreeMap::new(),
        )
        .expect_err("an embedded cleanup must be checked before the root is born");
    let message = format!("{error:#}");
    assert!(
        message.contains(UNSUPPORTED) && message.contains("nested/teardown"),
        "{message}"
    );
    assert!(store.runs.lock().unwrap().is_empty());
    assert!(store.recipes.lock().unwrap().is_empty());
}

#[test]
fn network_policy_birth_uses_pinned_source_instead_of_changed_settings() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    let store = Arc::new(MemoryRunStore::default());
    let execution = Arc::new(RecordingExecution::default());
    let kernel = test_kernel(
        execution.clone(),
        store.clone(),
        Arc::new(RecordingEvents::default()),
    );
    let mut http = invoke_external_step(
        "http",
        AdapterKind::Http,
        "fixture",
        "echo",
        BTreeMap::new(),
    );
    http.network_policy = Some(NetworkPolicy {
        mode: NetworkAccessMode::Allowlist,
        allow_hosts: vec!["service.example.test".to_string()],
        ..NetworkPolicy::default()
    });
    let definition = recipe("pinned_network", vec![invoke_step("work"), http], None);
    let bind = || {
        transist_core::bind_and_materialize_recipe(
            home.path(),
            workspace.path(),
            &definition,
            BTreeMap::new(),
            false,
            &DefaultHomeSettings,
            &TestPluginMetadata,
        )
        .expect("bind recipe")
        .recipe
    };

    write_network_default(home.path(), "allowlist");
    let pinned_allowlist = bind();
    assert_eq!(
        pinned_allowlist.steps[0].effective_network_policy_source,
        Some(NetworkPolicySource::Global)
    );
    write_network_default(home.path(), "none");
    let pinned_none = bind();
    let error = kernel
        .start_recipe(
            workspace.path(),
            home.path(),
            &pinned_allowlist,
            Some("denied"),
            BTreeMap::new(),
        )
        .expect_err("home drift must not make a pinned allowlist valid");
    assert!(format!("{error:#}").contains(UNSUPPORTED));
    assert!(!store.has_run("denied"));

    write_network_default(home.path(), "allowlist");
    let summary = kernel
        .execute_recipe(workspace.path(), home.path(), &pinned_none, Some("allowed"))
        .expect("a pinned none remains valid");
    assert_eq!(summary.status, KernelRunStatus::Success);
    let invocations = execution.invocations();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[0].request.policy["network"]["mode"], "none");
    assert_eq!(invocations[0].request.policy["network"]["source"], "global");
    assert_eq!(
        invocations[1].request.policy["network"]["mode"],
        "allowlist"
    );
    assert_eq!(invocations[1].request.policy["network"]["source"], "step");
}

fn managed_policy() -> NetworkPolicy {
    NetworkPolicy {
        mode: NetworkAccessMode::Managed,
        allow_hosts: vec![
            "zeta.example.test".to_string(),
            "alpha.example.test".to_string(),
        ],
        allow_ports: vec![8443, 443],
        tls_required: true,
        ..NetworkPolicy::default()
    }
}

fn managed_invoke(id: &str, adapter: AdapterKind) -> RecipeStep {
    let mut step = invoke_external_step(id, adapter, "fixture", "echo", BTreeMap::new());
    step.network_policy = Some(managed_policy());
    step
}

fn bind_for_managed_pinning(home: &Path, workspace: &Path, definition: &Recipe) -> Result<Recipe> {
    transist_core::bind_and_materialize_recipe(
        home,
        workspace,
        definition,
        BTreeMap::new(),
        false,
        &DefaultHomeSettings,
        &TestPluginMetadata,
    )
    .map(|bound| bound.recipe)
}

fn assert_managed_pinning_error(home: &Path, workspace: &Path, definition: &Recipe, site: &str) {
    let error = bind_for_managed_pinning(home, workspace, definition)
        .expect_err("invalid managed policy must fail at binding");
    let message = format!("{error:#}");
    assert!(
        message.contains("managed_egress_invalid") && message.contains(site),
        "expected managed_egress_invalid for {site}: {message}"
    );
}

#[test]
fn managed_pinning_sorts_exact_pairs_on_root_nested_and_cleanup_invokes() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    let mut consumer = managed_invoke("consume", AdapterKind::Mcp);
    consumer.with.insert(
        "message".to_string(),
        KernelValue::String("{{inputs.message}}".to_string()),
    );
    let mut child = recipe_with_inputs(
        "child",
        BTreeMap::from([(
            "message".to_string(),
            RecipeInputSpec {
                value_type: "string".to_string(),
                required: true,
                default: None,
                description: None,
            },
        )]),
        vec![consumer],
        None,
    );
    child.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Failed],
        step: managed_invoke("child_cleanup", AdapterKind::Process),
    });
    let mut definition = recipe(
        "root",
        vec![
            managed_invoke("produce", AdapterKind::Process),
            subflow_step_with_with(
                "nested",
                child,
                BTreeMap::from([(
                    "message".to_string(),
                    KernelValue::String("{{steps.produce.out.message}}".to_string()),
                )]),
            ),
        ],
        None,
    );
    definition.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Success],
        step: managed_invoke("root_cleanup", AdapterKind::Mcp),
    });

    let pinned = bind_for_managed_pinning(home.path(), workspace.path(), &definition)
        .expect("bind managed invokes without launching");
    let StepExecutionDescriptor::Subflow { recipe: child } = &pinned.steps[1].execution else {
        panic!("expected embedded recipe");
    };
    let pairs = [
        ("alpha.example.test".to_string(), 443),
        ("alpha.example.test".to_string(), 8443),
        ("zeta.example.test".to_string(), 443),
        ("zeta.example.test".to_string(), 8443),
    ];
    for step in [
        &pinned.steps[0],
        &child.steps[0],
        &child.cleanup[0].step,
        &pinned.cleanup[0].step,
    ] {
        let policy = &step.effective_network_policy;
        assert_eq!(
            step.effective_network_policy_source,
            Some(NetworkPolicySource::Step),
            "{}",
            step.id
        );
        assert_eq!(policy.mode, NetworkAccessMode::Managed, "{}", step.id);
        assert_eq!(
            policy.allow_hosts,
            ["alpha.example.test", "zeta.example.test"],
            "{}",
            step.id
        );
        assert_eq!(policy.allow_ports, [443, 8443], "{}", step.id);
        assert_eq!(policy.managed_pairs(), pairs, "{}", step.id);
        assert!(policy.tls_required, "{}", step.id);
    }

    let snapshot = yaml_serde::to_string(&pinned).expect("serialize pinned recipe");
    let persisted = yaml_serde::from_str(&snapshot).expect("read pinned recipe");
    write_network_default(home.path(), "none");
    let rebound = bind_for_managed_pinning(home.path(), workspace.path(), &persisted)
        .expect("changed home defaults must not invalidate pinned invokes");
    assert_eq!(rebound, pinned);
    assert_managed_pinning_error(home.path(), workspace.path(), &definition, "produce");

    let mut widened = rebound;
    let StepExecutionDescriptor::Subflow { recipe: child } = &mut widened.steps[1].execution else {
        panic!("expected embedded recipe");
    };
    child.cleanup[0]
        .step
        .effective_network_policy
        .allow_hosts
        .push("inherited.example.test".to_string());
    assert_managed_pinning_error(
        home.path(),
        workspace.path(),
        &widened,
        "nested/child_cleanup",
    );
}

#[test]
fn managed_pinning_rejects_invalid_step_scopes() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    for mut step in [
        invoke_external_step(
            "http",
            AdapterKind::Http,
            "fixture",
            "echo",
            BTreeMap::new(),
        ),
        control_step("control", "control.noop", BTreeMap::new()),
        subflow_step("call", recipe("leaf", vec![invoke_step("work")], None)),
    ] {
        step.network_policy = Some(managed_policy());
        let path = format!("nested/{}", step.id);
        let child = recipe("child", vec![step], None);
        let definition = recipe("root", vec![subflow_step("nested", child)], None);
        assert_managed_pinning_error(home.path(), workspace.path(), &definition, &path);
    }
}

#[test]
fn managed_pinning_rejects_managed_default_scopes() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    let mut definition = recipe("root", vec![invoke_step("work")], None);
    definition.network_policy = Some(managed_policy());
    assert_managed_pinning_error(home.path(), workspace.path(), &definition, "default");

    let definition = recipe("root", vec![subflow_step("nested", definition)], None);
    assert_managed_pinning_error(home.path(), workspace.path(), &definition, "nested/");

    let settings = HomeSettings {
        network_policy: Some(managed_policy()),
        ..HomeSettings::default()
    };
    std::fs::write(
        home.path().join("settings.yaml"),
        yaml_serde::to_string(&settings).expect("serialize home settings"),
    )
    .expect("write managed home default");
    let definition = recipe("root", vec![invoke_step("work")], None);
    assert_managed_pinning_error(home.path(), workspace.path(), &definition, "home");
}

#[test]
fn managed_pinning_rejects_conflicting_defaults_at_full_cleanup_path() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    let inherited = NetworkPolicy {
        allow_hosts: vec!["inherited.example.test".to_string()],
        allow_ports: vec![9443],
        ..NetworkPolicy::default()
    };
    let path = "outer/inner/teardown";

    for (root_default, outer_default, inner_default, home_mode) in [
        (Some(inherited.clone()), None, None, "any"),
        (None, Some(inherited.clone()), None, "any"),
        (None, None, Some(inherited), "any"),
        (None, None, None, "loopback"),
    ] {
        let mut inner = recipe("inner", vec![invoke_step("work")], None);
        inner.network_policy = inner_default;
        inner.cleanup.push(RecipeCleanupStep {
            when: vec![CleanupTrigger::Failed],
            step: managed_invoke("teardown", AdapterKind::Process),
        });
        let mut outer = recipe("outer", vec![subflow_step("inner", inner)], None);
        outer.network_policy = outer_default;
        let mut definition = recipe("root", vec![subflow_step("outer", outer)], None);
        definition.network_policy = root_default;
        write_network_default(home.path(), home_mode);
        assert_managed_pinning_error(home.path(), workspace.path(), &definition, path);
    }
}

const MANAGED_TUNNEL_RESOURCES: [&str; 4] = [
    "https://alpha.example.test:8443",
    "https://alpha.example.test:9443",
    "https://zeta.example.test:8443",
    "https://zeta.example.test:9443",
];

struct ManagedAuthorityMetadata(ProviderKind);

impl PluginMetadataPort for ManagedAuthorityMetadata {
    fn resolve_action(
        &self,
        _plugin_id: &str,
        _plugin_version: &str,
        _action: &str,
    ) -> Result<Option<PluginActionMetadata>> {
        Ok(Some(PluginActionMetadata {
            provider_kind: self.0,
            secret_inputs: vec![PluginSecretInput {
                name: "API_TOKEN".to_string(),
                required: true,
            }],
        }))
    }

    fn resolve_network_origin(
        &self,
        _plugin_id: &str,
        _plugin_version: &str,
    ) -> Result<Option<String>> {
        Ok(Some("https://manifest.example.test".to_string()))
    }
}

fn managed_authority_invoke(id: &str, adapter: AdapterKind) -> RecipeStep {
    let mut step = managed_invoke(id, adapter);
    step.network_policy = Some(NetworkPolicy {
        allow_ports: vec![9443, 8443],
        ..managed_policy()
    });
    let StepExecutionDescriptor::Invoke { plugin_version, .. } = &mut step.execution else {
        unreachable!("fixture is an invoke");
    };
    *plugin_version = Some("1.0.0".to_string());
    step.with.insert(
        "secret_refs".to_string(),
        KernelValue::Array(vec![KernelValue::String("API_TOKEN".to_string())]),
    );
    step
}

#[test]
fn managed_authority_pins_only_exact_tunnel_requests_for_network() {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    let metadata = ManagedAuthorityMetadata(ProviderKind::External);
    let mut definition = recipe(
        "managed_authority",
        vec![
            managed_authority_invoke("process", AdapterKind::Process),
            managed_authority_invoke("mcp", AdapterKind::Mcp),
        ],
        None,
    );
    let bind = |definition: &Recipe| {
        transist_core::bind_and_materialize_recipe(
            home.path(),
            workspace.path(),
            definition,
            BTreeMap::new(),
            false,
            &DefaultHomeSettings,
            &metadata,
        )
        .expect("bind recipe without launching")
        .recipe
    };
    let managed = bind(&definition);
    assert!(managed.capabilities_persisted);
    for step in &mut definition.steps {
        step.network_policy = Some(NetworkPolicy {
            mode: NetworkAccessMode::None,
            ..NetworkPolicy::default()
        });
    }
    let no_network = bind(&definition);

    for id in ["process", "mcp"] {
        let (network, other): (Vec<_>, Vec<_>) = managed.capabilities[id]
            .iter()
            .cloned()
            .partition(|request| request.capability == CapabilityName::Network);
        assert_eq!(
            network,
            MANAGED_TUNNEL_RESOURCES.map(|resource| CapabilityRequest {
                capability: CapabilityName::Network,
                resource: resource.to_string(),
                operations: vec!["tunnel".to_string()],
            }),
            "{id}"
        );
        assert_eq!(other, no_network.capabilities[id], "{id}");
    }
}

struct ManagedGrantEvidence {
    network_grants: Mutex<Option<Vec<CapabilityRequest>>>,
    evaluations: AtomicUsize,
}

impl PolicyPort for ManagedGrantEvidence {
    fn validate_run_start(&self, repo_root: &Path, workflow_ref: &str) -> Result<PolicyDecision> {
        AllowPolicy.validate_run_start(repo_root, workflow_ref)
    }

    fn validate_step_execution(
        &self,
        run_id: &str,
        step_id: &str,
        descriptor: &KernelValue,
    ) -> Result<PolicyDecision> {
        self.evaluations.fetch_add(1, Ordering::SeqCst);
        let network_grants = self.network_grants.lock().expect("network grants");
        let Some(network_grants) = network_grants.as_ref() else {
            return AllowPolicy.validate_step_execution(run_id, step_id, descriptor);
        };
        let descriptor = serde_json::Value::from(descriptor.clone());
        let requested: Vec<CapabilityRequest> =
            serde_json::from_value(descriptor["requested_capabilities"].clone())
                .expect("managed policy must receive requested capabilities");
        let mut granted = requested.clone();
        granted.retain(|request| request.capability != CapabilityName::Network);
        granted.extend(network_grants.iter().cloned());
        granted.sort_unstable();
        Ok(PolicyDecision {
            allowed: true,
            reason_code: None,
            message: None,
            payload: KernelValue::from_json(serde_json::json!({
                "policy_profile": "allowlist",
                "policy_id": "local_runtime_policy",
                "requested_capabilities": requested,
                "granted_capabilities": granted,
            })),
            remote_secret_policy: RemoteSecretPolicy {
                process: true,
                mcp: true,
                ..RemoteSecretPolicy::default()
            },
        })
    }
}

struct NoManagedAuthorityEffects;

impl SecretProviderPort for NoManagedAuthorityEffects {
    fn get_secret(&self, name: &str) -> Result<Option<String>> {
        panic!("blocked preparation resolved secret {name}");
    }

    fn has_secret(&self, name: &str) -> Result<bool> {
        panic!("blocked preparation checked secret {name}");
    }
}

impl ArtifactPort for NoManagedAuthorityEffects {
    fn write_artifact(&self, request: &ArtifactWriteRequest) -> Result<PathBuf> {
        panic!(
            "blocked preparation wrote artifact or transfer evidence: {}",
            request.logical_path
        );
    }

    fn read_artifact(&self, request: &ArtifactReadRequest) -> Result<KernelValue> {
        panic!("blocked preparation read artifact: {request:?}");
    }
}

fn assert_managed_authority_denied(
    definition: &Recipe,
    policy: Arc<dyn PolicyPort>,
    provider: ProviderKind,
    local_only: bool,
    expected_code: &str,
    expected_site: &str,
    case: &str,
) {
    let workspace = tempfile::tempdir().expect("workspace");
    let home = tempfile::tempdir().expect("home");
    let store = Arc::new(MemoryRunStore::default());
    let execution = Arc::new(RecordingExecution::default());
    let preflight = Arc::new(RecordingPreflight::default());
    let events = Arc::new(RecordingEvents::default());
    let unused = Arc::new(NoManagedAuthorityEffects);
    let kernel = RuntimeKernel::new(RuntimeServices::new(RuntimeServiceParts {
        execution: execution.clone(),
        artifacts: unused.clone(),
        run_store: store.clone(),
        lease: Arc::new(NoopLease::default()),
        control: Arc::new(NoopControlRequests),
        clock: Arc::new(FixedClock),
        ids: Arc::new(FixedIds),
        events: events.clone(),
        policy,
        preflight: preflight.clone(),
        secrets: unused,
        plugin_verifier: Arc::new(AllowPluginVerification),
        plugin_metadata: Arc::new(ManagedAuthorityMetadata(provider)),
        prompt_files: Arc::new(TestPromptFiles),
        home_settings: Arc::new(DefaultHomeSettings),
        telemetry: Arc::new(NoopTelemetry::default()),
    }));
    let run_id = "managed-denied";
    let trust = allowed_trust_decision(
        run_id,
        &definition.workflow.id,
        &definition.workflow.version,
    );
    let error = kernel
        .prepare_recipe_with_trust(
            workspace.path(),
            home.path(),
            definition,
            Some(run_id),
            BTreeMap::new(),
            true,
            Some(trust),
            local_only,
        )
        .expect_err("managed authority must fail during preparation");
    let message = format!("{error:#}");
    assert!(
        message.contains(expected_code) && message.contains(expected_site),
        "{case}: expected {expected_code} at {expected_site}: {message}"
    );
    assert!(store.runs.lock().unwrap().is_empty(), "{case}");
    assert!(store.recipes.lock().unwrap().is_empty(), "{case}");
    assert!(store.step_executions().is_empty(), "{case}");
    assert!(events.snapshot().is_empty(), "{case}");
    assert!(preflight.invocations().is_empty(), "{case}");
    assert!(execution.invocations().is_empty(), "{case}");
}

#[test]
fn managed_authority_requires_exact_policy_evidence_before_preparation_effects() {
    let exact = MANAGED_TUNNEL_RESOURCES.map(|resource| {
        CapabilityRequest::new(CapabilityName::Network, resource, ["tunnel"])
            .expect("valid tunnel grant")
    });
    let mut wrong_port = exact.to_vec();
    wrong_port[3] = CapabilityRequest::new(
        CapabilityName::Network,
        "https://zeta.example.test:443",
        ["tunnel"],
    )
    .expect("valid tunnel grant for a different port");
    let http_only = MANAGED_TUNNEL_RESOURCES
        .iter()
        .map(|resource| {
            CapabilityRequest::new(CapabilityName::Network, resource, ["connect", "redirect"])
                .expect("valid HTTP grant")
        })
        .collect();
    let cases = [
        ("no evidence", None),
        ("no network grants", Some(Vec::new())),
        ("missing pair", Some(exact[..3].to_vec())),
        ("wrong port", Some(wrong_port)),
        ("HTTP operations only", Some(http_only)),
    ];
    let definition = recipe(
        "managed_authority",
        vec![managed_authority_invoke("managed-invoke", AdapterKind::Mcp)],
        None,
    );

    for (case, network_grants) in cases {
        let policy = Arc::new(ManagedGrantEvidence {
            network_grants: Mutex::new(network_grants),
            evaluations: AtomicUsize::new(0),
        });
        assert_managed_authority_denied(
            &definition,
            policy.clone(),
            ProviderKind::External,
            false,
            "capability_not_granted",
            "managed-invoke",
            case,
        );
        assert!(policy.evaluations.load(Ordering::SeqCst) > 0, "{case}");
    }
    // Exact grants reach the independent backend check.
    assert_managed_authority_denied(
        &definition,
        Arc::new(ManagedGrantEvidence {
            network_grants: Mutex::new(Some(exact.to_vec())),
            evaluations: AtomicUsize::new(0),
        }),
        ProviderKind::External,
        false,
        "managed_egress_unavailable",
        "managed-invoke",
        "no backend",
    );
}

#[test]
fn managed_authority_local_only_rejects_both_provider_kinds_at_every_site() {
    let mut cleanup = recipe("managed_cleanup", vec![invoke_step("work")], None);
    cleanup.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Failed],
        step: managed_authority_invoke("teardown", AdapterKind::Mcp),
    });
    let nested_cleanup = recipe(
        "managed_nested_cleanup",
        vec![subflow_step("nested", cleanup.clone())],
        None,
    );
    let child = recipe(
        "managed_child",
        vec![managed_authority_invoke("child-invoke", AdapterKind::Mcp)],
        None,
    );
    let nested = recipe("managed_nested", vec![subflow_step("nested", child)], None);
    let root = recipe(
        "managed_root",
        vec![managed_authority_invoke(
            "root-invoke",
            AdapterKind::Process,
        )],
        None,
    );
    for provider in [ProviderKind::Local, ProviderKind::External] {
        for (definition, site) in [
            (&root, "root-invoke"),
            (&cleanup, "teardown"),
            (&nested, "nested/child-invoke"),
            (&nested_cleanup, "nested/teardown"),
        ] {
            assert_managed_authority_denied(
                definition,
                Arc::new(AllowPolicy),
                provider,
                true,
                "managed_egress_local_only",
                site,
                provider.as_str(),
            );
        }
    }
}
