// SPDX-License-Identifier: MPL-2.0
//! Read-only evidence inspection over published run directories.

use super::LocalInspectionStore;
use crate::atomic_io::AnchoredDir;
use crate::run_paths::{
    CONTAINED_RUNS_DIR_NAME, RUN_PROVENANCE_FILE_NAME, RUN_PROVENANCE_RECORD_SCHEMA_V1, RunLocator,
    load_run_locator, runs_root,
};
use crate::run_store::bytes_digest;
use crate::util::{STATE_JSON, STEP_EXECUTIONS_DIR, decode_run_record};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use transist_core::{PersistedRunRecord, RunProvenanceRecord, StepExecutionRecord};
use transist_protocol::{IdentifierKind, Recipe, validate_identifier};

mod managed_egress;
mod transfers;
pub use managed_egress::{ManagedAttemptRead, ManagedEgressScan};
pub use transfers::{
    RecordedTransferDispatch, TransferFileIssue, TransferFileIssueCode, TransferFileScan,
};

const RECIPE: &str = "recipe.yaml";
const SYNC_INTENT: &str = ".recipe-sync.intent.json";

/// Why an inspection record could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EvidenceReadCode {
    /// The expected record is absent.
    MissingRecord,
    /// An I/O error prevented the read.
    UnreadableRecord,
    /// The record or its path failed validation.
    InvalidRecord,
    /// Recipe synchronization has not completed.
    PendingSync,
}

impl EvidenceReadCode {
    pub(super) fn from_error(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<io::Error>() {
            Some(error) if error.kind() == io::ErrorKind::NotFound => Self::MissingRecord,
            Some(error)
                if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR))
                    || error.kind() == io::ErrorKind::InvalidInput =>
            {
                Self::InvalidRecord
            }
            Some(_) => Self::UnreadableRecord,
            None => Self::InvalidRecord,
        }
    }
}

/// Source of a failure that prevents inspection of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceReadSource {
    /// Published locator or run directory.
    Locator,
    /// Persisted run state.
    State,
    /// Recipe synchronization marker.
    Recipe,
}

/// A failed locator, state, or recipe-sync check. Contains no paths or payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvidenceReadError {
    /// The record that could not be inspected.
    pub source: EvidenceReadSource,
    /// Why the read failed.
    pub code: EvidenceReadCode,
}

impl std::fmt::Display for EvidenceReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:?}: {:?}", self.source, self.code)
    }
}

impl std::error::Error for EvidenceReadError {}

/// Explicit mode flags, before any defaults from typed records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct SavedRecordingFlags {
    /// Explicit trusted-execution value, if saved.
    pub trusted_execution_mode: Option<bool>,
    /// Explicit local-only value, if saved.
    pub local_only_mode: Option<bool>,
    /// Explicit independent transfer-recording contract, if saved.
    pub transfer_recording: Option<transist_core::TransferRecording>,
}

/// A bad execution file or a gap in a step's committed execution history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionReadIssue {
    /// Owning step, if it can be identified.
    pub step_id: Option<String>,
    /// Execution ordinal, if it can be identified.
    pub execution: Option<u32>,
    /// Why the record could not be used.
    pub code: EvidenceReadCode,
}

/// Independent records read from one run. A bad optional record leaves its
/// siblings available for inspection.
#[derive(Debug)]
pub struct RunEvidenceRead {
    pub(crate) anchor: Arc<AnchoredDir>,
    pub(crate) home: PathBuf,
    /// Validated published locator.
    pub locator: RunLocator,
    /// Validated run state.
    pub state: PersistedRunRecord,
    /// Mode values saved in state.
    pub state_mode: SavedRecordingFlags,
    /// Validated run-local provenance and its explicit mode values.
    pub provenance: Result<(RunProvenanceRecord, SavedRecordingFlags), EvidenceReadCode>,
    /// Pinned recipe, checked against the state's snapshot digest.
    pub recipe: Result<Recipe, EvidenceReadCode>,
    /// Immediate entries under `contained_runs`; these are names, not links.
    pub contained_names: Result<Vec<OsString>, EvidenceReadCode>,
    /// Readable execution records keyed by step and ordinal.
    pub executions: BTreeMap<String, BTreeMap<u32, StepExecutionRecord>>,
    /// Errors that did not prevent the rest of the run from being read.
    pub issues: Vec<ExecutionReadIssue>,
}

impl RunEvidenceRead {
    pub(crate) fn ensure_sync_complete(&self) -> Result<(), EvidenceReadError> {
        ensure_sync_complete(&self.anchor)
    }
}

impl LocalInspectionStore {
    /// Reads one published run without recovery or changes to its files.
    pub fn read_run_evidence(&self, run_id: &str) -> Result<RunEvidenceRead, EvidenceReadError> {
        let locator_error = |error| EvidenceReadError {
            source: EvidenceReadSource::Locator,
            code: EvidenceReadCode::from_error(&error),
        };
        let locator = load_run_locator(&self.root, run_id).map_err(locator_error)?;
        let path = runs_root(&self.root).join(locator.relative_path_buf().map_err(|_| {
            EvidenceReadError {
                source: EvidenceReadSource::Locator,
                code: EvidenceReadCode::InvalidRecord,
            }
        })?);
        let anchor = Arc::new(AnchoredDir::open(&path).map_err(locator_error)?);
        ensure_sync_complete(&anchor)?;

        let state_path = Path::new(STATE_JSON);
        let (state, state_mode) = (|| {
            let raw = anchor.read_regular(state_path)?;
            let flags = serde_json::from_slice(&raw)?;
            let state = decode_run_record(
                &raw,
                state_path,
                || Some(locator.root_run_id.clone()),
                false,
            )?;
            state.validate_contract_versions()?;
            anyhow::ensure!(state.run_id == run_id, "run state identity mismatch");
            Ok((state, flags))
        })()
        .map_err(|error| EvidenceReadError {
            source: EvidenceReadSource::State,
            code: EvidenceReadCode::from_error(&error),
        })?;

        let provenance = read_provenance(&anchor, &state);
        let recipe = read_recipe(&anchor, &state);
        let contained_names = list_optional(&anchor, Path::new(CONTAINED_RUNS_DIR_NAME));
        let (executions, issues) = read_executions(&anchor, &state);
        ensure_sync_complete(&anchor)?;
        Ok(RunEvidenceRead {
            anchor,
            home: self.root.clone(),
            locator,
            state,
            state_mode,
            provenance,
            recipe,
            contained_names,
            executions,
            issues,
        })
    }
}

pub(super) fn list_names(anchor: &AnchoredDir, path: &Path) -> anyhow::Result<Vec<OsString>> {
    #[cfg(unix)]
    {
        anchor.list_bounded(path, usize::MAX)
    }
    #[cfg(not(unix))]
    {
        let _ = (anchor, path);
        Err(io::Error::from(io::ErrorKind::Unsupported).into())
    }
}

pub(super) fn ensure_sync_complete(anchor: &AnchoredDir) -> Result<(), EvidenceReadError> {
    let names = list_names(anchor, Path::new("")).map_err(|error| EvidenceReadError {
        source: EvidenceReadSource::Recipe,
        code: EvidenceReadCode::from_error(&error),
    })?;
    if names.iter().any(|name| name == SYNC_INTENT) {
        return Err(EvidenceReadError {
            source: EvidenceReadSource::Recipe,
            code: EvidenceReadCode::PendingSync,
        });
    }
    Ok(())
}

pub(super) fn list_optional(
    anchor: &AnchoredDir,
    path: &Path,
) -> Result<Vec<OsString>, EvidenceReadCode> {
    match list_names(anchor, path).map_err(|error| EvidenceReadCode::from_error(&error)) {
        Err(EvidenceReadCode::MissingRecord) => Ok(Vec::new()),
        result => result,
    }
}

fn read_provenance(
    anchor: &AnchoredDir,
    state: &PersistedRunRecord,
) -> Result<(RunProvenanceRecord, SavedRecordingFlags), EvidenceReadCode> {
    (|| {
        let raw = anchor.read_regular(Path::new(RUN_PROVENANCE_FILE_NAME))?;
        let mut value: Value = serde_json::from_slice(&raw)?;
        let flags = SavedRecordingFlags::deserialize(&value)?;
        if let Some(fields) = value.as_object_mut() {
            fields
                .entry("trusted_execution_mode")
                .or_insert(Value::Bool(false));
        }
        let record: RunProvenanceRecord = serde_json::from_value(value)?;
        anyhow::ensure!(
            record.schema == RUN_PROVENANCE_RECORD_SCHEMA_V1
                && record.run_id == state.run_id
                && record.workflow_id == state.workflow_id
                && record.workflow_version == state.workflow_version,
            "provenance schema or identity mismatch"
        );
        Ok((record, flags))
    })()
    .map_err(|error| EvidenceReadCode::from_error(&error))
}

fn read_recipe(
    anchor: &AnchoredDir,
    state: &PersistedRunRecord,
) -> Result<Recipe, EvidenceReadCode> {
    let raw = anchor
        .read_regular(Path::new(RECIPE))
        .map_err(|error| EvidenceReadCode::from_error(&error))?;
    let snapshot = state
        .recipe_snapshot
        .as_ref()
        .ok_or(EvidenceReadCode::MissingRecord)?;
    if snapshot.path != RECIPE || snapshot.sha256 != bytes_digest(&raw) {
        return Err(EvidenceReadCode::InvalidRecord);
    }
    let recipe: Recipe =
        yaml_serde::from_slice(&raw).map_err(|_| EvidenceReadCode::InvalidRecord)?;
    if recipe.schema != "transist.recipe.v1"
        || recipe.workflow.id != state.workflow_id
        || recipe.workflow.version != state.workflow_version
    {
        return Err(EvidenceReadCode::InvalidRecord);
    }
    Ok(recipe)
}

type ExecutionRecords = BTreeMap<String, BTreeMap<u32, StepExecutionRecord>>;

fn read_executions(
    anchor: &AnchoredDir,
    state: &PersistedRunRecord,
) -> (ExecutionRecords, Vec<ExecutionReadIssue>) {
    let root = Path::new(STEP_EXECUTIONS_DIR);
    let mut records = BTreeMap::new();
    let mut issues = Vec::new();
    let cleanup_steps = state.cleanup.iter().flat_map(|cleanup| &cleanup.steps);
    let steps = state
        .steps
        .iter()
        .chain(cleanup_steps)
        .map(|(id, step)| (id.as_str(), step))
        .collect::<BTreeMap<_, _>>();
    match list_optional(anchor, root) {
        Ok(names) => {
            for name in names {
                let Some(step_id) = name.to_str().filter(|id| {
                    validate_identifier(IdentifierKind::StepId, id).is_ok()
                        && steps.contains_key(*id)
                }) else {
                    issues.push(ExecutionReadIssue {
                        step_id: None,
                        execution: None,
                        code: EvidenceReadCode::InvalidRecord,
                    });
                    continue;
                };
                records.insert(
                    step_id.to_string(),
                    read_step_executions(anchor, &root.join(step_id), state, step_id, &mut issues),
                );
            }
        }
        Err(code) => issues.push(ExecutionReadIssue {
            step_id: None,
            execution: None,
            code,
        }),
    }
    for (step_id, step) in steps {
        let lifetime_count = step
            .executions
            .max(state.executions.get(step_id).copied().unwrap_or_default());
        let present = records
            .get(step_id)
            .into_iter()
            .flat_map(|records| records.keys().copied())
            .filter(|ordinal| *ordinal <= lifetime_count)
            .chain(issues.iter().filter_map(|issue| {
                (issue.step_id.as_deref() == Some(step_id))
                    .then_some(issue.execution)
                    .flatten()
                    .filter(|ordinal| *ordinal <= lifetime_count)
            }))
            .collect::<std::collections::BTreeSet<_>>();
        // Mark the start of each missing range, without allocating from the
        // saved execution count alone.
        let mut next = 1;
        let end = u64::from(lifetime_count) + 1;
        for observed in present.into_iter().map(u64::from).chain([end]) {
            if next < observed {
                issues.push(ExecutionReadIssue {
                    step_id: validate_identifier(IdentifierKind::StepId, step_id)
                        .is_ok()
                        .then(|| step_id.to_string()),
                    execution: Some(next as u32),
                    code: EvidenceReadCode::MissingRecord,
                });
            }
            next = observed + 1;
        }
    }
    (records, issues)
}

pub(super) fn execution_ordinal(name: &str, suffix: &str) -> Option<u32> {
    let ordinal = name
        .strip_prefix("execution_")?
        .strip_suffix(suffix)?
        .parse()
        .ok()?;
    (ordinal > 0 && name == format!("execution_{ordinal:03}{suffix}")).then_some(ordinal)
}

fn read_step_executions(
    anchor: &AnchoredDir,
    dir: &Path,
    state: &PersistedRunRecord,
    step_id: &str,
    issues: &mut Vec<ExecutionReadIssue>,
) -> BTreeMap<u32, StepExecutionRecord> {
    let mut records = BTreeMap::new();
    let mut issue = |execution, code| {
        issues.push(ExecutionReadIssue {
            step_id: Some(step_id.to_string()),
            execution,
            code,
        });
    };
    match list_optional(anchor, dir) {
        Ok(names) => {
            for name in names {
                let Some(name) = name.to_str() else {
                    issue(None, EvidenceReadCode::InvalidRecord);
                    continue;
                };
                if name.starts_with('.') || name.ends_with(".tmp") {
                    continue;
                }
                let Some(ordinal) = execution_ordinal(name, ".json") else {
                    issue(None, EvidenceReadCode::InvalidRecord);
                    continue;
                };
                let result = (|| {
                    let raw = anchor.read_regular(&dir.join(name))?;
                    let record: StepExecutionRecord = serde_json::from_slice(&raw)?;
                    anyhow::ensure!(
                        record.run_id == state.run_id
                            && record.step_id == step_id
                            && record.execution == ordinal
                            && record.result.as_ref().is_none_or(|result| {
                                result.run_id == state.run_id
                                    && result.step_id == step_id
                                    && result.execution == ordinal
                            }),
                        "execution identity mismatch"
                    );
                    Ok(record)
                })();
                match result {
                    Ok(record) => {
                        records.insert(ordinal, record);
                    }
                    Err(error) => issue(Some(ordinal), EvidenceReadCode::from_error(&error)),
                }
            }
        }
        Err(code) => issue(None, code),
    }
    records
}

#[cfg(test)]
mod managed_egress_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transfer_tests;
