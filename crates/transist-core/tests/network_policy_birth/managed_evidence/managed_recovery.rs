// SPDX-License-Identifier: MPL-2.0
use super::*;
use transist_core::{CleanupPhaseState, KernelRunRecoveryState};

fn recovery_recipe() -> Recipe {
    recipe(
        "managed_recovery",
        vec![
            managed_invoke("committed", AdapterKind::Process),
            managed_invoke("retry", AdapterKind::Mcp),
        ],
        None,
    )
}

fn fail_first_attempt(fixture: &ManagedEvidenceFixture, run_id: &str, step_id: &str) {
    fixture
        .execution
        .failures
        .lock()
        .expect("planned failures")
        .insert((run_id.to_string(), step_id.to_string(), 1));
}

fn revoke_tunnel_grant(fixture: &ManagedEvidenceFixture) -> CapabilityRequest {
    fixture
        .policy
        .network_grants
        .lock()
        .expect("network grants")
        .as_mut()
        .expect("allowlist policy")
        .pop()
        .expect("tunnel grant to revoke")
}

fn assert_policy_blocked(preflight: &PersistedPreflightRecord, step_id: &str) {
    assert_eq!(preflight.status, PreflightStatus::Failed);
    assert!(preflight.checks.iter().any(|check| {
        check.status == PreflightStatus::Failed
            && check.kind == "step_policy"
            && check.step_ids == [step_id]
            && check.message.contains("capability_not_granted")
    }));
}

fn assert_committed_attempts(
    fixture: &ManagedEvidenceFixture,
    expected: &[(&str, &str, u32, &str)],
) {
    let calls = fixture.execution.calls.lock().expect("calls");
    assert_eq!(calls.len(), expected.len());
    assert_eq!(fixture.store.step_executions().len(), expected.len());
    let mut invoke_ids = BTreeSet::new();
    let mut passwords = BTreeSet::new();
    let mut evidence_paths = BTreeSet::new();
    for (call, &(run_id, step_id, execution, status)) in calls.iter().zip(expected) {
        assert_eq!(
            (call.run_id.as_str(), call.step_id.as_str(), call.execution),
            (run_id, step_id, execution)
        );
        assert!(invoke_ids.insert(&call.invoke_id), "reused an invoke ID");
        assert!(
            passwords.insert(&call.password),
            "reused a managed password"
        );
        let (backend, counts) = if step_id == "teardown" {
            ("bwrap", [0, 2, 0, 4])
        } else {
            ("sandbox_exec", [3, 0, 1, 0])
        };
        let result = fixture.assert_invoke_evidence(call, backend, counts);
        assert_eq!(result.status, status);
        let run_root = fixture
            .home
            .path()
            .join("runs")
            .join(format!("run_{run_id}"));
        let evidence_path = std::fs::canonicalize(&result.evidence[0].path).unwrap();
        assert!(
            evidence_path.starts_with(std::fs::canonicalize(run_root).unwrap()),
            "evidence belongs to another run: {}",
            evidence_path.display()
        );
        assert!(
            evidence_paths.insert(evidence_path),
            "reused an evidence path"
        );
    }
}

#[test]
fn managed_recovery_resume_keeps_committed_work_and_replay_starts_a_separate_run() {
    let fixture = ManagedEvidenceFixture::new();
    let source = "managed-source";
    let replay = "managed-replay";
    fail_first_attempt(&fixture, source, "retry");
    assert_eq!(
        fixture.run(&recovery_recipe(), source),
        KernelRunStatus::Failed
    );
    let initial_history = fixture.store.step_executions();
    let pinned = fixture.store.load_recipe_snapshot(source).unwrap();
    write_network_default(fixture.home.path(), "none");

    let resumed = fixture
        .kernel
        .resume_run(fixture.workspace.path(), fixture.home.path(), source)
        .expect("resume managed run");
    assert_eq!(resumed.status, KernelRunStatus::Success);
    assert_eq!(fixture.store.run_json(source)["resume_count"], 1);
    let resumed_history = fixture.store.step_executions();
    assert_eq!(
        &resumed_history[..initial_history.len()],
        initial_history.as_slice()
    );

    let replayed = fixture
        .kernel
        .replay_run(
            fixture.workspace.path(),
            fixture.home.path(),
            source,
            Some(replay),
        )
        .expect("replay pinned managed run");
    assert_eq!(replayed.status, KernelRunStatus::Success);
    assert_eq!(replayed.run_id, replay);
    let lineage = &fixture.store.run_json(replay)["lineage"];
    assert_eq!(lineage["source_run_id"], source);
    assert_eq!(lineage["root_run_id"], replay);
    assert_eq!(fixture.store.load_recipe_snapshot(source).unwrap(), pinned);
    assert_eq!(
        &fixture.store.step_executions()[..resumed_history.len()],
        resumed_history.as_slice()
    );
    assert_committed_attempts(
        &fixture,
        &[
            (source, "committed", 1, "success"),
            (source, "retry", 1, "failed"),
            (source, "retry", 2, "success"),
            (replay, "committed", 1, "success"),
            (replay, "retry", 1, "success"),
        ],
    );
}

#[test]
fn managed_recovery_revoked_grant_blocks_resume_and_replay() {
    let fixture = ManagedEvidenceFixture::new();
    let source = "managed-revoked";
    fail_first_attempt(&fixture, source, "retry");
    assert_eq!(
        fixture.run(&recovery_recipe(), source),
        KernelRunStatus::Failed
    );
    let pinned = fixture.store.load_recipe_snapshot(source).unwrap();
    let history = fixture.store.step_executions();
    revoke_tunnel_grant(&fixture);

    let resumed = fixture
        .kernel
        .resume_run(fixture.workspace.path(), fixture.home.path(), source)
        .expect("resume reports failed preflight");
    assert_eq!(resumed.status, KernelRunStatus::Failed);
    let record = fixture.store.load_run(source).unwrap().unwrap();
    assert_policy_blocked(&record.preflight.expect("resume preflight"), "retry");

    let replay = "managed-revoked-replay";
    let error = fixture
        .kernel
        .replay_run(
            fixture.workspace.path(),
            fixture.home.path(),
            source,
            Some(replay),
        )
        .expect_err("replay requires current grants for the pinned policy");
    assert!(format!("{error:#}").contains("capability_not_granted"));
    assert!(!fixture.store.has_run(replay));
    assert_eq!(fixture.store.load_recipe_snapshot(source).unwrap(), pinned);
    assert_eq!(fixture.store.step_executions(), history);
    assert_committed_attempts(
        &fixture,
        &[
            (source, "committed", 1, "success"),
            (source, "retry", 1, "failed"),
        ],
    );
}

#[test]
fn managed_recovery_cleanup_retry_requires_current_grant_and_gets_fresh_permit() {
    let fixture = ManagedEvidenceFixture::new();
    let run_id = "managed-cleanup-retry";
    let mut definition = recipe(
        "managed_cleanup_recovery",
        vec![managed_invoke("work", AdapterKind::Process)],
        None,
    );
    definition.cleanup.push(RecipeCleanupStep {
        when: vec![CleanupTrigger::Failed],
        step: managed_invoke("teardown", AdapterKind::Mcp),
    });
    fail_first_attempt(&fixture, run_id, "work");
    fail_first_attempt(&fixture, run_id, "teardown");
    assert_eq!(fixture.run(&definition, run_id), KernelRunStatus::Failed);
    let pinned = fixture.store.load_recipe_snapshot(run_id).unwrap();
    let failed_history = fixture.store.step_executions();
    let revoked = revoke_tunnel_grant(&fixture);

    fixture
        .kernel
        .cleanup_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect_err("cleanup cannot dispatch without the pinned grant");
    let record = fixture.store.load_run(run_id).unwrap().unwrap();
    assert_eq!(
        record.recovery_state,
        Some(KernelRunRecoveryState::CleanupRequired)
    );
    let cleanup = record.cleanup.expect("cleanup record");
    assert_eq!(cleanup.state, CleanupPhaseState::Failed);
    assert_policy_blocked(&cleanup.preflight.expect("cleanup preflight"), "teardown");
    assert_eq!(fixture.store.step_executions(), failed_history);
    assert_eq!(fixture.execution.calls.lock().unwrap().len(), 2);

    fixture
        .policy
        .network_grants
        .lock()
        .expect("network grants")
        .as_mut()
        .expect("allowlist policy")
        .push(revoked);
    fixture
        .kernel
        .cleanup_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("retry cleanup after restoring its tunnel grant");
    let record = fixture.store.load_run(run_id).unwrap().unwrap();
    assert_eq!(
        record.recovery_state,
        Some(KernelRunRecoveryState::CleanupCompleted)
    );
    assert_eq!(fixture.store.load_recipe_snapshot(run_id).unwrap(), pinned);
    assert_eq!(
        &fixture.store.step_executions()[..failed_history.len()],
        failed_history.as_slice()
    );
    assert_committed_attempts(
        &fixture,
        &[
            (run_id, "work", 1, "failed"),
            (run_id, "teardown", 1, "failed"),
            (run_id, "teardown", 2, "success"),
        ],
    );
}

#[test]
fn managed_recovery_interrupted_attempt_has_no_committed_evidence() {
    let fixture = ManagedEvidenceFixture::new();
    let run_id = "managed-interrupted";
    let definition = recipe(
        "managed_interrupt_recovery",
        vec![managed_invoke("work", AdapterKind::Process)],
        None,
    );
    transist_core::set(transist_core::FAULT_STEP_RESULT_PROMOTION);
    let interrupted = fixture.kernel.execute_recipe(
        fixture.workspace.path(),
        fixture.home.path(),
        &definition,
        Some(run_id),
    );
    transist_core::clear();
    interrupted.expect_err("fault before committing the execution");
    assert!(fixture.store.step_executions().is_empty());

    let recovered = fixture
        .kernel
        .run_started_run(fixture.workspace.path(), fixture.home.path(), run_id)
        .expect("recover interrupted managed invoke");
    assert_eq!(recovered.status, KernelRunStatus::Success);
    let calls = fixture.execution.calls.lock().expect("calls");
    let [first, retry] = calls.as_slice() else {
        panic!("expected an interrupted attempt and its replacement");
    };
    assert_eq!(first.execution, 1);
    assert_eq!(retry.execution, 2);
    assert_ne!(first.invoke_id, retry.invoke_id);
    assert!(
        first.password != retry.password,
        "reused a managed password"
    );
    assert_eq!(fixture.store.step_executions().len(), 2);
    let record = fixture
        .store
        .load_step_execution(run_id, "work", 1)
        .unwrap()
        .unwrap();
    assert_eq!(record.status, "interrupted");
    assert_eq!(
        record.request.expect("saved request").invoke_id,
        first.invoke_id
    );
    assert!(
        record.result.is_none(),
        "interrupted attempt has no committed result"
    );
    let result = fixture.assert_invoke_evidence(retry, "sandbox_exec", [3, 0, 1, 0]);
    assert_eq!(result.status, "success");
}
