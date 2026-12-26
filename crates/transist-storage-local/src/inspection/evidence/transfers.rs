// SPDX-License-Identifier: MPL-2.0
//! Read-only inspection of run-local external transfer files.

use super::{EvidenceReadCode, RunEvidenceRead, execution_ordinal, list_optional};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use transist_core::ExternalTransferRef;
use transist_protocol::{ExternalTransferRecord, IdentifierKind, validate_identifier};

/// One valid recorded external dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedTransferDispatch {
    /// Step that made the dispatch.
    pub step_id: String,
    /// One-based execution ordinal.
    pub execution: u32,
    /// Plugin ID from the matching immutable request, when present.
    pub plugin_id: Option<String>,
    /// Action from the matching immutable request, when present.
    pub action: Option<String>,
    /// Canonical path relative to the run root.
    pub evidence_path: String,
}

/// Reason a transfer file or reference could not be reconciled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TransferFileIssueCode {
    /// A referenced canonical file is absent.
    MissingFile,
    /// A file or its enclosing path is malformed or unsafe.
    InvalidFile,
    /// The ledger has an unlisted, duplicate, or conflicting entry.
    LedgerMismatch,
}

/// An issue found while inspecting transfer evidence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TransferFileIssue {
    /// Owning step, if known.
    pub step_id: Option<String>,
    /// Execution ordinal, if known.
    pub execution: Option<u32>,
    /// Classification of the issue.
    pub code: TransferFileIssueCode,
}

/// Valid dispatches and independently collected inspection issues.
#[derive(Debug, Default)]
pub struct TransferFileScan {
    /// Valid files, ordered by step and execution.
    pub dispatches: Vec<RecordedTransferDispatch>,
    /// Deduplicated issues.
    pub issues: Vec<TransferFileIssue>,
}

type Key = (String, u32);

fn path_for(step: &str, execution: u32) -> String {
    format!(
        "artifacts/{step}/execution_{execution:03}/evidence/transist_external_transfer_{execution}.json"
    )
}

fn issue(issues: &mut BTreeSet<TransferFileIssue>, key: Option<&Key>, code: TransferFileIssueCode) {
    issues.insert(TransferFileIssue {
        step_id: key.map(|key| key.0.clone()),
        execution: key.map(|key| key.1),
        code,
    });
}

fn key_from_path(path: &str) -> Option<Key> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 5 || parts[0] != "artifacts" || parts[3] != "evidence" {
        return None;
    }
    validate_identifier(IdentifierKind::StepId, parts[1]).ok()?;
    let execution = execution_ordinal(parts[2], "")?;
    (path == path_for(parts[1], execution)).then(|| (parts[1].to_owned(), execution))
}

fn reference_matches(reference: &ExternalTransferRef, record: &ExternalTransferRecord) -> bool {
    reference.step_id == record.step_id
        && reference.destination == record.destination
        && reference.adapter_kind == record.adapter_kind.as_str()
        && reference.provider == record.provider
        && reference.provider_kind == record.provider_kind.as_str()
        && reference.content_hash == record.content_hash
        && reference.timestamp_ms == record.timestamp_ms
}

impl RunEvidenceRead {
    /// Scans canonical transfer files and compares them with saved references.
    ///
    /// Reads stay beneath the run anchor and never follow a path from a reference.
    /// Invalid files do not hide valid siblings. This does not verify delivery.
    pub fn scan_transfer_files(&self) -> TransferFileScan {
        let mut issues = BTreeSet::new();
        let (valid, invalid) = self.discover_transfers(&mut issues);
        self.check_ledger(&valid, &invalid, &mut issues);
        self.check_result_references(&valid, &invalid, &mut issues);
        TransferFileScan {
            dispatches: self.attribute_transfers(&valid),
            issues: issues.into_iter().collect(),
        }
    }

    fn discover_transfers(
        &self,
        issues: &mut BTreeSet<TransferFileIssue>,
    ) -> (BTreeMap<Key, ExternalTransferRecord>, BTreeSet<Key>) {
        let mut valid = BTreeMap::<Key, ExternalTransferRecord>::new();
        let mut invalid = BTreeSet::<Key>::new();
        let root = Path::new("artifacts");
        match list_optional(&self.anchor, root) {
            Ok(steps) => {
                for step in steps {
                    let Some(step) = step
                        .to_str()
                        .filter(|s| validate_identifier(IdentifierKind::StepId, s).is_ok())
                    else {
                        issue(issues, None, TransferFileIssueCode::InvalidFile);
                        continue;
                    };
                    let step_dir = root.join(step);
                    let executions = match list_optional(&self.anchor, &step_dir) {
                        Ok(executions) => executions,
                        Err(_) => {
                            issues.insert(TransferFileIssue {
                                step_id: Some(step.to_owned()),
                                execution: None,
                                code: TransferFileIssueCode::InvalidFile,
                            });
                            continue;
                        }
                    };
                    for name in executions {
                        let Some(execution) =
                            name.to_str().and_then(|name| execution_ordinal(name, ""))
                        else {
                            continue;
                        };
                        let key = (step.to_owned(), execution);
                        let dir = step_dir.join(&name).join("evidence");
                        let names = match list_optional(&self.anchor, &dir) {
                            Ok(names) => names,
                            Err(_) => {
                                invalid.insert(key.clone());
                                issue(issues, Some(&key), TransferFileIssueCode::InvalidFile);
                                continue;
                            }
                        };
                        let expected = format!("transist_external_transfer_{execution}.json");
                        for name in names {
                            let Some(name) = name.to_str() else { continue };
                            if !name.starts_with("transist_external_transfer_")
                                || !name.ends_with(".json")
                            {
                                continue;
                            }
                            let ordinal = name
                                .strip_prefix("transist_external_transfer_")
                                .and_then(|value| value.strip_suffix(".json"));
                            if !ordinal.is_some_and(|value| {
                                !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
                            }) {
                                continue;
                            }
                            if name != expected {
                                issue(issues, Some(&key), TransferFileIssueCode::InvalidFile);
                                continue;
                            }
                            let result = self
                                .anchor
                                .read_regular(&dir.join(name))
                                .ok()
                                .and_then(|raw| {
                                    serde_json::from_slice::<ExternalTransferRecord>(&raw).ok()
                                })
                                .filter(|record| {
                                    record.schema == transist_protocol::EXTERNAL_TRANSFER_SCHEMA_V1
                                        && record.run_id == self.state.run_id
                                        && record.step_id == step
                                        && record.execution == execution
                                        && record.provider_kind.is_external()
                                        && record.policy_decision.allowed
                                });
                            if let Some(record) = result {
                                valid.insert(key.clone(), record);
                            } else {
                                invalid.insert(key.clone());
                                issue(issues, Some(&key), TransferFileIssueCode::InvalidFile);
                            }
                        }
                    }
                }
            }
            Err(_) => issue(issues, None, TransferFileIssueCode::InvalidFile),
        }

        (valid, invalid)
    }

    fn check_ledger(
        &self,
        valid: &BTreeMap<Key, ExternalTransferRecord>,
        invalid: &BTreeSet<Key>,
        issues: &mut BTreeSet<TransferFileIssue>,
    ) {
        if let Ok((provenance, _)) = &self.provenance {
            let ledger = &provenance.external_transfer_summary;
            if ledger.count != ledger.external_transfers.len() as u64
                || ledger.count != valid.len() as u64
            {
                issue(issues, None, TransferFileIssueCode::LedgerMismatch);
            }
            let mut listed = BTreeSet::new();
            for entry in &ledger.external_transfers {
                let Some(key) = key_from_path(&entry.evidence_path) else {
                    issue(issues, None, TransferFileIssueCode::LedgerMismatch);
                    continue;
                };
                if !listed.insert(key.clone()) {
                    issue(issues, Some(&key), TransferFileIssueCode::LedgerMismatch);
                }
                if entry.step_id != key.0 {
                    issue(issues, Some(&key), TransferFileIssueCode::LedgerMismatch);
                }
                match valid.get(&key) {
                    Some(record) if !reference_matches(entry, record) => {
                        issue(issues, Some(&key), TransferFileIssueCode::LedgerMismatch);
                    }
                    None if !invalid.contains(&key) => {
                        self.issue_for_reference(&key, issues);
                    }
                    _ => {}
                }
            }
            for key in valid.keys().filter(|key| !listed.contains(*key)) {
                issue(issues, Some(key), TransferFileIssueCode::LedgerMismatch);
            }
        }
    }

    fn check_result_references(
        &self,
        valid: &BTreeMap<Key, ExternalTransferRecord>,
        invalid: &BTreeSet<Key>,
        issues: &mut BTreeSet<TransferFileIssue>,
    ) {
        for (step, executions) in &self.executions {
            for (&execution, execution_record) in executions {
                let key = (step.clone(), execution);
                let expected = path_for(step, execution);
                if let Some(result) = &execution_record.result {
                    for reference in &result.evidence {
                        let path = Path::new(&reference.path);
                        let transfer_name =
                            path.file_name().and_then(|s| s.to_str()).is_some_and(|s| {
                                s.starts_with("transist_external_transfer_") && s.ends_with(".json")
                            });
                        if !transfer_name {
                            continue;
                        }
                        let safe = !path
                            .components()
                            .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
                        if !safe || !path.ends_with(Path::new(&expected)) {
                            issue(issues, Some(&key), TransferFileIssueCode::InvalidFile);
                        } else if !valid.contains_key(&key) && !invalid.contains(&key) {
                            self.issue_for_reference(&key, issues);
                        }
                    }
                }
            }
        }
    }

    fn issue_for_reference(&self, key: &Key, issues: &mut BTreeSet<TransferFileIssue>) {
        let code = match self
            .anchor
            .read_regular(Path::new(&path_for(&key.0, key.1)))
        {
            Err(error)
                if EvidenceReadCode::from_error(&error) == EvidenceReadCode::MissingRecord =>
            {
                TransferFileIssueCode::MissingFile
            }
            _ => TransferFileIssueCode::InvalidFile,
        };
        issue(issues, Some(key), code);
    }

    fn attribute_transfers(
        &self,
        valid: &BTreeMap<Key, ExternalTransferRecord>,
    ) -> Vec<RecordedTransferDispatch> {
        valid
            .keys()
            .map(|(step, execution)| {
                let request = self
                    .executions
                    .get(step)
                    .and_then(|records| records.get(execution))
                    .and_then(|record| record.request.as_ref())
                    .filter(|request| {
                        request.run_id == self.state.run_id
                            && request.workflow_id == self.state.workflow_id
                            && request.step.id == *step
                            && request.step.execution == *execution
                    });
                RecordedTransferDispatch {
                    step_id: step.clone(),
                    execution: *execution,
                    plugin_id: request
                        .and_then(|request| request.metadata.get("plugin_id"))
                        .and_then(|value| value.as_str())
                        .map(str::to_owned),
                    action: request.map(|request| request.action.clone()),
                    evidence_path: path_for(step, *execution),
                }
            })
            .collect()
    }
}
