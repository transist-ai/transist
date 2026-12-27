// SPDX-License-Identifier: MPL-2.0
use super::*;
use transist_protocol::{
    CleanupTrigger, NetworkAccessMode, NetworkPolicy, NetworkPolicySource, RecipeCleanupStep,
};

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
