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
