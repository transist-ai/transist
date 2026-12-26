// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::run_paths::{plan_run_locator, resolve_run_root, run_locator_path, write_run_locator};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use transist_core::{KernelRunSnapshot, PersistedRunRecord, StepExecutionRecord};

fn fixture(home: &Path) -> PathBuf {
    let locator = plan_run_locator(home, "run-1", None).unwrap();
    write_run_locator(home, &locator).unwrap();
    let root = resolve_run_root(home, "run-1").unwrap();
    fs::create_dir_all(&root).unwrap();
    let state = PersistedRunRecord::from_snapshot(
        KernelRunSnapshot::new("run-1", "wf", "v1", &["step".to_string()]),
        None,
        None,
        BTreeMap::new(),
        0,
        1,
        1,
    );
    fs::write(root.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
    root
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, path: &Path, entries: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                entries.insert(
                    relative,
                    fs::read_link(path)
                        .unwrap()
                        .as_os_str()
                        .as_encoded_bytes()
                        .to_vec(),
                );
            } else if kind.is_dir() {
                entries.insert(relative, Vec::new());
                visit(root, &path, entries);
            } else {
                entries.insert(relative, fs::read(path).unwrap());
            }
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}

fn write_execution(root: &Path, file_ordinal: u32, record_ordinal: u32) {
    let dir = root.join("step_executions/step");
    fs::create_dir_all(&dir).unwrap();
    let record = StepExecutionRecord {
        document_revisions: Vec::new(),
        run_id: "run-1".into(),
        step_id: "step".into(),
        execution: record_ordinal,
        status: "success".into(),
        started_at_ms: None,
        finished_at_ms: None,
        retry_wait_until_ms: None,
        request: None,
        result: None,
        metrics_validation_errors: None,
        state_mutations: Vec::new(),
    };
    fs::write(
        dir.join(format!("execution_{file_ordinal:03}.json")),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}

#[test]
fn evidence_read_moved_home_is_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let old = temp.path().join("old");
    let new = temp.path().join("new");
    fixture(&old);
    fs::rename(old, &new).unwrap();
    let before = snapshot(&new);
    let evidence = LocalInspectionStore::new(&new)
        .read_run_evidence("run-1")
        .unwrap();
    assert_eq!(evidence.locator.run_id, "run-1");
    assert_eq!(evidence.state.run_id, "run-1");
    assert_eq!(before, snapshot(&new));
}

#[test]
fn evidence_read_missing_and_corrupt_locators_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    fixture(home);
    let locator = run_locator_path(home, "run-1");
    fs::remove_file(&locator).unwrap();
    let before = snapshot(home);
    let error = LocalInspectionStore::new(home)
        .read_run_evidence("run-1")
        .unwrap_err();
    assert!(matches!(error.code, EvidenceReadCode::MissingRecord));
    assert_eq!(before, snapshot(home));

    fs::write(&locator, b"{bad").unwrap();
    let before = snapshot(home);
    let error = LocalInspectionStore::new(home)
        .read_run_evidence("run-1")
        .unwrap_err();
    assert!(matches!(error.code, EvidenceReadCode::InvalidRecord));
    assert_eq!(before, snapshot(home));
    assert!(
        LocalInspectionStore::new(home)
            .read_run_evidence("../outside")
            .is_err()
    );
}

#[test]
fn evidence_read_state_schema_and_identity_are_checked() {
    let temp = tempfile::tempdir().unwrap();
    let root = fixture(temp.path());
    let path = root.join("state.json");
    let original: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (field, value) in [("schema", "future.schema"), ("run_id", "another-run")] {
        let mut state = original.clone();
        state[field] = value.into();
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        let before = snapshot(temp.path());
        let error = LocalInspectionStore::new(temp.path())
            .read_run_evidence("run-1")
            .unwrap_err();
        assert!(matches!(error.code, EvidenceReadCode::InvalidRecord));
        assert_eq!(before, snapshot(temp.path()));
    }
}

#[test]
fn evidence_read_pending_sync_never_repairs() {
    let temp = tempfile::tempdir().unwrap();
    let root = fixture(temp.path());
    fs::write(root.join(".recipe-sync.intent.json"), b"pending").unwrap();
    let before = snapshot(temp.path());
    let error = LocalInspectionStore::new(temp.path())
        .read_run_evidence("run-1")
        .unwrap_err();
    assert!(matches!(error.code, EvidenceReadCode::PendingSync));
    assert_eq!(before, snapshot(temp.path()));
}

#[test]
fn evidence_read_bad_execution_does_not_hide_valid_sibling() {
    let temp = tempfile::tempdir().unwrap();
    let root = fixture(temp.path());
    let state_path = root.join("state.json");
    let mut state: PersistedRunRecord =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state.executions.insert("step".into(), 5);
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    write_execution(&root, 1, 1);
    write_execution(&root, 2, 99);
    write_execution(&root, 4, 4);
    let before = snapshot(temp.path());
    let evidence = LocalInspectionStore::new(temp.path())
        .read_run_evidence("run-1")
        .unwrap();
    assert_eq!(evidence.executions["step"][&1].execution, 1);
    assert_eq!(evidence.executions["step"][&4].execution, 4);
    assert!(!evidence.executions["step"].contains_key(&2));
    assert_eq!(
        evidence.issues,
        [
            ExecutionReadIssue {
                step_id: Some("step".into()),
                execution: Some(2),
                code: EvidenceReadCode::InvalidRecord,
            },
            ExecutionReadIssue {
                step_id: Some("step".into()),
                execution: Some(3),
                code: EvidenceReadCode::MissingRecord,
            },
            ExecutionReadIssue {
                step_id: Some("step".into()),
                execution: Some(5),
                code: EvidenceReadCode::MissingRecord,
            },
        ]
    );
    assert_eq!(before, snapshot(temp.path()));
}

#[test]
fn evidence_read_recipe_is_bound_to_state_and_flags_keep_presence() {
    let temp = tempfile::tempdir().unwrap();
    let root = fixture(temp.path());
    let recipe = "schema: transist.recipe.v1\nworkflow: {id: wf, version: v1}\n";
    fs::write(root.join(RECIPE), recipe).unwrap();
    let path = root.join(STATE_JSON);
    let mut state: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    state
        .as_object_mut()
        .unwrap()
        .remove("trusted_execution_mode");
    state["recipe_snapshot"] = serde_json::json!({
        "path": RECIPE,
        "sha256": bytes_digest(recipe.as_bytes())
    });
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let store = LocalInspectionStore::new(temp.path());
    let evidence = store.read_run_evidence("run-1").unwrap();
    assert_eq!(evidence.state_mode.trusted_execution_mode, None);
    assert_eq!(evidence.state_mode.local_only_mode, Some(false));
    assert_eq!(evidence.recipe.unwrap().workflow.id, "wf");
    fs::write(root.join(RECIPE), format!("{recipe}# changed\n")).unwrap();
    assert_eq!(
        store
            .read_run_evidence("run-1")
            .unwrap()
            .recipe
            .unwrap_err(),
        EvidenceReadCode::InvalidRecord
    );
}

#[cfg(unix)]
#[test]
fn evidence_read_rejects_symlinked_state_and_run_root() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let root = fixture(&home);
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::rename(root.join("state.json"), outside.join("state.json")).unwrap();
    symlink(outside.join("state.json"), root.join("state.json")).unwrap();
    let before = snapshot(temp.path());
    assert!(
        LocalInspectionStore::new(&home)
            .read_run_evidence("run-1")
            .is_err()
    );
    assert_eq!(before, snapshot(temp.path()));

    fs::remove_file(root.join("state.json")).unwrap();
    fs::rename(&root, outside.join("run")).unwrap();
    symlink(outside.join("run"), &root).unwrap();
    let before = snapshot(temp.path());
    assert!(
        LocalInspectionStore::new(&home)
            .read_run_evidence("run-1")
            .is_err()
    );
    assert_eq!(before, snapshot(temp.path()));
}
