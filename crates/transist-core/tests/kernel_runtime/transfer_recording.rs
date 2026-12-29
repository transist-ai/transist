// SPDX-License-Identifier: MPL-2.0
use super::*;
use transist_protocol::ExternalTransferRecord;

fn transfers(store: &MemoryRunStore, run_id: &str) -> Vec<ExternalTransferRecord> {
    store
        .step_executions()
        .into_iter()
        .filter(|record| record["run_id"] == run_id)
        .filter_map(|record| record["result"]["evidence"].as_array().cloned())
        .flatten()
        .filter_map(|file| {
            let path = Path::new(file["path"].as_str().unwrap());
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("transist_external_transfer_")
                .then(|| serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap())
        })
        .collect()
}

#[test]
fn legacy_retry_stays_disabled_and_replay_starts_recording() {
    let repo = tempfile::tempdir().unwrap();
    let home = test_home_dir(&repo);
    let execution = Arc::new(RecordingExecution::default());
    let store = Arc::new(MemoryRunStore::default());
    let kernel = test_kernel_with_artifacts(
        execution.clone(),
        store.clone(),
        Arc::new(RecordingEvents::default()),
        Arc::new(RunOwnedArtifacts {
            home_dir: home.clone(),
        }),
    );
    let source = "legacy";
    let replay = "replay";
    let recipe = recipe(
        "transfer_demo",
        vec![invoke_step_with(
            "emit",
            BTreeMap::from([(
                "url".into(),
                KernelValue::String("https://api.example.test/private?input=value".into()),
            )]),
        )],
        None,
    );
    kernel
        .start_recipe(repo.path(), &home, &recipe, Some(source), BTreeMap::new())
        .unwrap();
    let mut record = store.load_run(source).unwrap().unwrap();
    assert_eq!(
        record.transfer_recording,
        Some(transist_core::TransferRecording::Always)
    );
    record.transfer_recording = None;
    store.inject_record(record);

    execution.plan_result(source, "emit", 1, failed_result(source, "emit", 1, "boom"));
    let first = kernel.run_started_run(repo.path(), &home, source).unwrap();
    assert_eq!(first.status, KernelRunStatus::Failed);
    let resumed = kernel.resume_run(repo.path(), &home, source).unwrap();
    assert_eq!(resumed.status, KernelRunStatus::Success);
    let source_state = store.run_json(source);
    assert_eq!(source_state["steps"]["emit"]["executions"], 2);
    assert!(source_state.get("transfer_recording").is_none());
    assert!(transfers(&store, source).is_empty());

    let replayed = kernel
        .replay_run(repo.path(), &home, source, Some(replay))
        .unwrap();
    assert_eq!(replayed.status, KernelRunStatus::Success);
    let replay_state = store.run_json(replay);
    assert_eq!(replay_state["transfer_recording"], "always");
    assert_eq!(replay_state["trusted_execution_mode"], false);
    assert_eq!(store.run_json(source), source_state);
    let recorded = transfers(&store, replay);
    let [transfer] = recorded.as_slice() else {
        panic!("expected one transfer, got {recorded:?}");
    };
    assert_eq!(transfer.run_id, replay);
    assert_eq!(transfer.step_id, "emit");
    assert_eq!(transfer.execution, 1);
    assert_eq!(transfer.policy_decision.mode, "default");
    assert_eq!(transfer.provider.as_deref(), Some("shell"));
    assert_eq!(
        transfer.destination.as_deref(),
        Some("api.example.test:443")
    );
    assert_eq!(transfer.content_hash, None);
    assert_eq!(transfer.bytes_sent, None);
}

#[test]
fn nested_child_records_each_automatic_retry_and_resume_once() {
    let repo = tempfile::tempdir().unwrap();
    let home = test_home_dir(&repo);
    let execution = Arc::new(RecordingExecution::default());
    let store = Arc::new(MemoryRunStore::default());
    let kernel = test_kernel_with_artifacts(
        execution.clone(),
        store.clone(),
        Arc::new(RecordingEvents::default()),
        Arc::new(RunOwnedArtifacts {
            home_dir: home.clone(),
        }),
    );
    let root = "root";
    let child = "root__child";
    let child_recipe = recipe(
        "transfer_child",
        vec![invoke_step_with(
            "emit",
            BTreeMap::from([
                ("retry_max".into(), serde_json::json!(1).into()),
                ("retry_wait_ms".into(), serde_json::json!(0).into()),
            ]),
        )],
        None,
    );
    let root_recipe = recipe(
        "transfer_root",
        vec![subflow_step("child", child_recipe)],
        None,
    );
    for ordinal in [1, 2] {
        execution.plan_result(
            child,
            "emit",
            ordinal,
            failed_result(child, "emit", ordinal, "boom"),
        );
    }

    let first = kernel
        .execute_recipe(repo.path(), &home, &root_recipe, Some(root))
        .unwrap();
    assert_eq!(first.status, KernelRunStatus::Failed);
    assert_eq!(store.run_json(root)["transfer_recording"], "always");
    assert_eq!(store.run_json(child)["transfer_recording"], "always");
    assert_eq!(store.run_json(child)["lineage"]["parent_run_id"], root);
    let first_transfers = transfers(&store, child);
    assert_eq!(
        first_transfers
            .iter()
            .map(|record| record.execution)
            .collect::<Vec<_>>(),
        [1, 2]
    );

    let resumed = kernel.resume_run(repo.path(), &home, root).unwrap();
    assert_eq!(resumed.status, KernelRunStatus::Success);
    assert!(transfers(&store, root).is_empty());
    let recorded = transfers(&store, child);
    assert_eq!(&recorded[..2], &first_transfers);
    assert_eq!(
        recorded
            .iter()
            .map(|record| record.execution)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(store.run_json(child)["transfer_recording"], "always");
}
