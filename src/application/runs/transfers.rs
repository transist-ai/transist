// SPDX-License-Identifier: MPL-2.0
//! External transfer evidence for a selected run and its contained descendants.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use transist_protocol::runtime::{ExecutionResult, StepExecutionDescriptor, WorkflowRef};
use transist_protocol::{IdentifierKind, validate_identifier};
use transist_storage_local::inspection::{
    EvidenceReadCode, EvidenceReadSource, LocalInspectionStore, RunEvidenceRead,
    SavedRecordingFlags, TransferFileIssueCode,
};
use transist_storage_local::run_paths::{
    CONTAINED_RUNS_DIR_NAME, RUN_DIR_PREFIX, RunLocator, load_run_locator, run_dir_name,
};

pub(super) mod execution_policy;
pub(super) mod managed_egress;
pub(super) mod markdown;

/// Recorded external dispatches and evidence gaps for one selected run tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTreeTransferSummary {
    /// Requested run ID, which can be a contained run.
    pub run_id: String,
    /// Valid files for the requested run.
    pub direct_count: usize,
    /// Valid files for its included descendants.
    pub descendant_count: usize,
    /// Sum of the direct and descendant counts.
    pub total_count: usize,
    /// Whether the recorded evidence has gaps.
    pub completeness: TransferCompleteness,
    /// Selected run first, followed by descendants in run ID order.
    pub runs: Vec<RunTransferRow>,
    /// Valid files in run, step, and numeric execution order.
    pub dispatches: Vec<RunTransferDispatch>,
    /// Sorted, distinct evidence gaps.
    pub gaps: Vec<RunTransferGap>,
}

/// Completeness of the records checked, not of actual network traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferCompleteness {
    /// All included runs had recording enabled and no gaps were found.
    Complete,
    /// Recording was unavailable, or at least one gap was found.
    Partial,
}

/// Saved recording mode for one included run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferRecordingMode {
    /// Independent recording, trusted execution, or local-only mode was enabled.
    Enabled,
    /// Both legacy modes were explicitly disabled.
    Disabled,
    /// The mode flags were incomplete or conflicting.
    Unknown,
}

/// Per-run contribution to a run-tree transfer report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTransferRow {
    /// Included run ID.
    pub run_id: String,
    /// Parent within the selected tree, absent for the selected run.
    pub parent_run_id: Option<String>,
    /// Recording mode inferred from saved flags.
    pub recording_mode: TransferRecordingMode,
    /// Number of valid transfer files for this run.
    pub recorded_count: usize,
}

/// A valid external transfer record from one execution attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTransferDispatch {
    /// Owning run ID.
    pub run_id: String,
    /// Owning step ID.
    pub step_id: String,
    /// One-based execution ordinal.
    pub execution: u32,
    /// Plugin ID from the matching immutable execution request.
    pub plugin_id: Option<String>,
    /// Action from that same request.
    pub action: Option<String>,
    /// Evidence file path relative to the owning run.
    pub evidence_path: String,
}

/// One reason the recorded evidence could be incomplete.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RunTransferGap {
    /// Run to which the gap applies.
    pub run_id: String,
    /// Owning step, if known.
    pub step_id: Option<String>,
    /// Owning execution, if known.
    pub execution: Option<u32>,
    /// Source of the gap.
    pub source: TransferGapSource,
    /// Reason for the gap.
    pub code: TransferGapCode,
}

/// Record or relationship checked for a gap, ordered by serialized name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferGapSource {
    /// Relationship between a parent step and a child run.
    ChildLink,
    /// Immutable step execution history.
    Execution,
    /// Published locator or run directory.
    Locator,
    /// Saved run provenance and transfer ledger.
    Provenance,
    /// Digest-pinned recipe.
    Recipe,
    /// Saved recording flags.
    Recording,
    /// Saved run state.
    State,
    /// Canonical external transfer file or reference.
    TransferFile,
}

/// Stable gap codes, ordered by serialized name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferGapCode {
    /// An interrupted invoke may have dispatched before its evidence was saved.
    InterruptedExecution,
    /// A transfer file or its path failed validation.
    InvalidFile,
    /// A record or its identity failed validation.
    InvalidRecord,
    /// The run-local ledger differs from observed files.
    LedgerMismatch,
    /// A child link does not match the saved run tree.
    LinkConflict,
    /// A referenced transfer file is absent.
    MissingFile,
    /// An expected record is absent.
    MissingRecord,
    /// Saved mode flags disagree, or files contradict the saved mode.
    ModeConflict,
    /// The run or its provenance is not final.
    NotFinalized,
    /// Recipe synchronization has not completed.
    PendingSync,
    /// Recording was explicitly disabled.
    RecordingDisabled,
    /// Recording mode could not be established.
    RecordingUnknown,
    /// An I/O error prevented a record read.
    UnreadableRecord,
}

pub(super) struct RunTreeEvidence {
    pub(super) run_id: String,
    pub(super) nodes: BTreeMap<String, RunTreeNode>,
    gaps: BTreeSet<RunTransferGap>,
}

pub(super) struct RunTreeNode {
    pub(super) parent_run_id: Option<String>,
    pub(super) records: Option<RunEvidenceRead>,
}

/// Inspects recorded external transfers for a run and its contained descendants.
pub fn run_tree_transfer_summary(home: &Path, run_id: &str) -> Result<RunTreeTransferSummary> {
    Ok(read_run_tree(home, run_id)?.summary())
}

pub(super) fn read_run_tree(home: &Path, run_id: &str) -> Result<RunTreeEvidence> {
    let store = LocalInspectionStore::new(home);
    let root = store.read_run_evidence(run_id)?;
    let mut tree = RunTreeEvidence {
        run_id: run_id.to_string(),
        nodes: BTreeMap::new(),
        gaps: BTreeSet::new(),
    };
    let mut pending = vec![(None, root)];
    let mut discovered = BTreeSet::from([run_id.to_string()]);
    while let Some((parent_run_id, run)) = pending.pop() {
        let current_id = run.state.run_id.clone();
        let subflows = subflow_steps(&run);
        for (child_id, candidates) in tree.child_candidates(&run, &subflows) {
            match store.read_run_evidence(&child_id) {
                Ok(child) => {
                    let step = matching_child_step(&run, &child, &subflows);
                    tree.reject_edges(&current_id, &candidates, step);
                    if step.is_some_and(|step| {
                        candidates.contained || candidates.links.iter().any(|link| link.0 == step)
                    }) && discovered.insert(child_id)
                    {
                        pending.push((Some(current_id.clone()), child));
                    }
                }
                Err(error) => {
                    let locator = load_run_locator(home, &child_id);
                    if locator
                        .as_ref()
                        .is_ok_and(|locator| !direct_child(&run.locator, locator))
                        || (locator.is_err() && candidates.links.is_empty())
                    {
                        tree.reject_edges(&current_id, &candidates, None);
                        continue;
                    }
                    if discovered.contains(&child_id) {
                        continue;
                    }
                    tree.gaps.insert(RunTransferGap::new(
                        &child_id,
                        None,
                        None,
                        error.source.into(),
                        error.code.into(),
                    ));
                    let placeholder = RunTreeNode {
                        parent_run_id: Some(current_id.clone()),
                        records: None,
                    };
                    if locator.is_ok() {
                        tree.nodes.insert(child_id, placeholder);
                    } else {
                        tree.nodes.entry(child_id).or_insert(placeholder);
                    }
                }
            }
        }
        tree.nodes.insert(
            current_id,
            RunTreeNode {
                parent_run_id,
                records: Some(run),
            },
        );
    }
    Ok(tree)
}

#[derive(Default)]
struct ChildCandidates {
    links: BTreeSet<(String, u32)>,
    contained: bool,
}

fn subflow_steps(run: &RunEvidenceRead) -> BTreeMap<&str, &WorkflowRef> {
    run.recipe
        .iter()
        .flat_map(|recipe| &recipe.steps)
        .filter(|step| validate_identifier(IdentifierKind::StepId, &step.id).is_ok())
        .filter_map(|step| match &step.execution {
            StepExecutionDescriptor::Subflow { recipe } => {
                Some((step.id.as_str(), &recipe.workflow))
            }
            _ => None,
        })
        .collect()
}

fn direct_child(parent: &RunLocator, child: &RunLocator) -> bool {
    child.parent_run_id.as_deref() == Some(parent.run_id.as_str())
        && child.root_run_id == parent.root_run_id
        && Path::new(&child.relative_path)
            == Path::new(&parent.relative_path)
                .join(CONTAINED_RUNS_DIR_NAME)
                .join(run_dir_name(&child.run_id))
}

fn matching_child_step<'a>(
    parent: &RunEvidenceRead,
    child: &'a RunEvidenceRead,
    subflows: &BTreeMap<&str, &WorkflowRef>,
) -> Option<&'a str> {
    let lineage = child.state.lineage.as_ref()?;
    let step = lineage.parent_step_id.as_deref()?;
    let workflow = subflows.get(step)?;
    (direct_child(&parent.locator, &child.locator)
        && lineage.parent_run_id.as_deref() == Some(parent.state.run_id.as_str())
        && lineage.root_run_id == parent.locator.root_run_id
        && child.state.workflow_id == workflow.id
        && child.state.workflow_version == workflow.version)
        .then_some(step)
}

fn subflow_results<'a>(
    run: &'a RunEvidenceRead,
    step: &str,
) -> impl Iterator<Item = &'a ExecutionResult> {
    let committed = run
        .executions
        .get(step)
        .into_iter()
        .flat_map(|records| records.values().filter_map(|record| record.result.as_ref()));
    let projected = run
        .state
        .steps
        .get(step)
        .and_then(|state| state.last_result.as_ref());
    committed.chain(projected)
}

impl RunTreeEvidence {
    fn child_candidates(
        &mut self,
        run: &RunEvidenceRead,
        subflows: &BTreeMap<&str, &WorkflowRef>,
    ) -> BTreeMap<String, ChildCandidates> {
        let run_id = &run.state.run_id;
        let mut children = BTreeMap::<String, ChildCandidates>::new();
        for &step in subflows.keys() {
            for result in subflow_results(run, step) {
                let Some(child) = result.output.get("child_run_id") else {
                    continue;
                };
                let ordinal = (result.execution > 0).then_some(result.execution);
                let id = child.as_str().filter(|id| {
                    result.run_id == *run_id
                        && result.step_id == step
                        && ordinal.is_some()
                        && validate_identifier(IdentifierKind::RunRef, id).is_ok()
                });
                if let Some(id) = id {
                    children
                        .entry(id.to_string())
                        .or_default()
                        .links
                        .insert((step.to_string(), result.execution));
                } else {
                    self.gaps
                        .insert(RunTransferGap::link_conflict(run_id, Some(step), ordinal));
                }
            }
        }
        match &run.contained_names {
            Ok(names) if run.recipe.is_ok() => {
                for name in names {
                    let Some(id) = name
                        .to_str()
                        .and_then(|name| name.strip_prefix(RUN_DIR_PREFIX))
                    else {
                        continue;
                    };
                    if validate_identifier(IdentifierKind::RunRef, id).is_ok() {
                        children.entry(id.to_string()).or_default().contained = true;
                    } else {
                        self.gaps
                            .insert(RunTransferGap::link_conflict(run_id, None, None));
                    }
                }
            }
            Err(code) => {
                self.gaps.insert(RunTransferGap::new(
                    run_id,
                    None,
                    None,
                    TransferGapSource::ChildLink,
                    (*code).into(),
                ));
            }
            _ => {}
        }
        children
    }

    fn reject_edges(
        &mut self,
        parent: &str,
        candidates: &ChildCandidates,
        valid_step: Option<&str>,
    ) {
        for (step, execution) in &candidates.links {
            if Some(step.as_str()) != valid_step {
                self.gaps.insert(RunTransferGap::link_conflict(
                    parent,
                    Some(step),
                    Some(*execution),
                ));
            }
        }
        if candidates.contained && valid_step.is_none() && candidates.links.is_empty() {
            self.gaps
                .insert(RunTransferGap::link_conflict(parent, None, None));
        }
    }

    pub(super) fn summary(&self) -> RunTreeTransferSummary {
        let mut gaps = self.gaps.clone();
        let mut dispatches = Vec::new();
        let mut runs = Vec::new();
        let mut direct_count = 0;
        for (run_id, node) in &self.nodes {
            let before = dispatches.len();
            let mode = match &node.records {
                Some(run) => summarize_run(run, &mut dispatches, &mut gaps),
                None => {
                    gaps.insert(RunTransferGap::recording(
                        run_id,
                        TransferGapCode::RecordingUnknown,
                    ));
                    TransferRecordingMode::Unknown
                }
            };
            let row = RunTransferRow {
                run_id: run_id.clone(),
                parent_run_id: node.parent_run_id.clone(),
                recording_mode: mode,
                recorded_count: dispatches.len() - before,
            };
            if *run_id == self.run_id {
                direct_count = row.recorded_count;
                runs.insert(0, row);
            } else {
                runs.push(row);
            }
        }
        RunTreeTransferSummary {
            run_id: self.run_id.clone(),
            direct_count,
            descendant_count: dispatches.len() - direct_count,
            total_count: dispatches.len(),
            completeness: if gaps.is_empty() {
                TransferCompleteness::Complete
            } else {
                TransferCompleteness::Partial
            },
            runs,
            dispatches,
            gaps: gaps.into_iter().collect(),
        }
    }
}

fn summarize_run(
    run: &RunEvidenceRead,
    dispatches: &mut Vec<RunTransferDispatch>,
    gaps: &mut BTreeSet<RunTransferGap>,
) -> TransferRecordingMode {
    use TransferGapCode::*;
    use TransferGapSource::*;
    let id = &run.state.run_id;
    if let Err(code) = run.recipe {
        gaps.insert(RunTransferGap::new(id, None, None, Recipe, code.into()));
    }
    if let Err(code) = run.provenance {
        gaps.insert(RunTransferGap::new(id, None, None, Provenance, code.into()));
    }
    if !run.state.status.is_terminal()
        || run
            .state
            .cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.state == transist_core::CleanupPhaseState::Running)
    {
        gaps.insert(RunTransferGap::new(id, None, None, State, NotFinalized));
    }
    if run
        .provenance
        .as_ref()
        .ok()
        .and_then(|(record, _)| record.finalized_at_ms)
        .is_none()
    {
        gaps.insert(RunTransferGap::new(
            id,
            None,
            None,
            Provenance,
            NotFinalized,
        ));
    }
    gaps.extend(run.issues.iter().map(|issue| {
        RunTransferGap::new(
            id,
            issue.step_id.as_deref(),
            issue.execution,
            Execution,
            issue.code.into(),
        )
    }));
    let provenance_mode = run.provenance.as_ref().ok().map(|(_, flags)| *flags);
    let (mode, local_only) = recording_mode(id, run.state_mode, provenance_mode, gaps);
    let known_local_only =
        local_only && provenance_mode.and_then(|flags| flags.local_only_mode) != Some(false);
    if !known_local_only
        && (run.state_mode.transfer_recording.is_some()
            || provenance_mode.is_some_and(|flags| flags.transfer_recording.is_some()))
    {
        for (step, records) in &run.executions {
            let descriptor = run.recipe.as_ref().ok().and_then(|recipe| {
                recipe
                    .steps
                    .iter()
                    .chain(recipe.cleanup.iter().map(|cleanup| &cleanup.step))
                    .find(|candidate| candidate.id == *step)
                    .map(|candidate| &candidate.execution)
            });
            let possible_invoke = descriptor.is_none_or(|execution| {
                matches!(execution, StepExecutionDescriptor::Invoke { .. })
            });
            for (&execution, record) in records {
                if record.status != "interrupted" {
                    continue;
                }
                let declared_local = record.request.as_ref().is_some_and(|request| {
                    request.run_id == *id
                        && request.workflow_id == run.state.workflow_id
                        && request.step.id == *step
                        && request.step.execution == execution
                        && request.metadata["provider_kind"].as_str() == Some("local")
                });
                if !declared_local && (possible_invoke || record.request.is_some()) {
                    gaps.insert(RunTransferGap::new(
                        id,
                        Some(step),
                        Some(execution),
                        Execution,
                        InterruptedExecution,
                    ));
                }
            }
        }
    }
    let scan = run.scan_transfer_files();
    gaps.extend(scan.issues.into_iter().map(|issue| {
        let (source, code) = match issue.code {
            TransferFileIssueCode::InvalidFile => (TransferFile, InvalidFile),
            TransferFileIssueCode::MissingFile => (TransferFile, MissingFile),
            TransferFileIssueCode::LedgerMismatch => (Provenance, LedgerMismatch),
        };
        RunTransferGap::new(id, issue.step_id.as_deref(), issue.execution, source, code)
    }));
    for dispatch in scan.dispatches {
        if !run
            .executions
            .get(&dispatch.step_id)
            .is_some_and(|records| records.contains_key(&dispatch.execution))
            && !run.issues.iter().any(|issue| {
                issue.step_id.as_deref() == Some(dispatch.step_id.as_str())
                    && (issue.execution.is_none() || issue.execution == Some(dispatch.execution))
            })
        {
            gaps.insert(RunTransferGap::new(
                id,
                Some(&dispatch.step_id),
                Some(dispatch.execution),
                Execution,
                MissingRecord,
            ));
        }
        if mode == TransferRecordingMode::Disabled || local_only {
            gaps.insert(RunTransferGap::new(
                id,
                Some(&dispatch.step_id),
                Some(dispatch.execution),
                Recording,
                ModeConflict,
            ));
        }
        dispatches.push(RunTransferDispatch {
            run_id: id.clone(),
            step_id: dispatch.step_id,
            execution: dispatch.execution,
            plugin_id: dispatch.plugin_id,
            action: dispatch.action,
            evidence_path: dispatch.evidence_path,
        });
    }
    mode
}

fn recording_mode(
    id: &str,
    state: SavedRecordingFlags,
    provenance: Option<SavedRecordingFlags>,
    gaps: &mut BTreeSet<RunTransferGap>,
) -> (TransferRecordingMode, bool) {
    use TransferGapCode::*;
    use TransferRecordingMode::*;
    let conflict = |state: Option<bool>, provenance: Option<bool>| {
        state
            .zip(provenance)
            .is_some_and(|(left, right)| left != right)
    };
    let provenance_readable = provenance.is_some();
    let provenance = provenance.unwrap_or_default();
    let trusted = state
        .trusted_execution_mode
        .or(provenance.trusted_execution_mode);
    let local = state.local_only_mode.or(provenance.local_only_mode);
    let (mode, code) = if conflict(
        state.trusted_execution_mode,
        provenance.trusted_execution_mode,
    ) || conflict(state.local_only_mode, provenance.local_only_mode)
        || (provenance_readable && state.transfer_recording != provenance.transfer_recording)
    {
        (Unknown, Some(ModeConflict))
    } else if state.transfer_recording.is_some() || provenance.transfer_recording.is_some() {
        (Enabled, None)
    } else {
        match (trusted, local) {
            (Some(true), _) | (_, Some(true)) => (Enabled, None),
            (Some(false), Some(false)) => (Disabled, Some(RecordingDisabled)),
            _ => (Unknown, Some(RecordingUnknown)),
        }
    };
    if let Some(code) = code {
        gaps.insert(RunTransferGap::recording(id, code));
    }
    (mode, local == Some(true))
}

impl RunTransferGap {
    fn new(
        run_id: &str,
        step_id: Option<&str>,
        execution: Option<u32>,
        source: TransferGapSource,
        code: TransferGapCode,
    ) -> Self {
        Self {
            run_id: run_id.to_string(),
            step_id: step_id.map(str::to_string),
            execution,
            source,
            code,
        }
    }

    fn link_conflict(run_id: &str, step_id: Option<&str>, execution: Option<u32>) -> Self {
        Self::new(
            run_id,
            step_id,
            execution,
            TransferGapSource::ChildLink,
            TransferGapCode::LinkConflict,
        )
    }

    fn recording(run_id: &str, code: TransferGapCode) -> Self {
        Self::new(run_id, None, None, TransferGapSource::Recording, code)
    }
}

impl From<EvidenceReadCode> for TransferGapCode {
    fn from(code: EvidenceReadCode) -> Self {
        match code {
            EvidenceReadCode::MissingRecord => Self::MissingRecord,
            EvidenceReadCode::UnreadableRecord => Self::UnreadableRecord,
            EvidenceReadCode::InvalidRecord => Self::InvalidRecord,
            EvidenceReadCode::PendingSync => Self::PendingSync,
        }
    }
}

impl From<EvidenceReadSource> for TransferGapSource {
    fn from(source: EvidenceReadSource) -> Self {
        match source {
            EvidenceReadSource::Locator => Self::Locator,
            EvidenceReadSource::State => Self::State,
            EvidenceReadSource::Recipe => Self::Recipe,
        }
    }
}

#[cfg(test)]
#[path = "../run_transfer_tests.rs"]
pub(super) mod tests;
