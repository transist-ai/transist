// SPDX-License-Identifier: MPL-2.0
//! Execution-policy inspection over saved run evidence.

use super::managed_egress::{ManagedEgressAttempt, ManagedEgressSummary};
use super::markdown::label;
use super::{
    RunTreeEvidence, RunTreeNode, TransferGapCode, TransferRecordingMode, read_run_tree,
    recording_mode,
};
use crate::execution_policy::projection::{changes, grants, recipe_step, request_evaluation};
use crate::execution_policy::{
    Completeness, ExecutionPolicyReport, ExecutionPolicyView, GrantCoverage, HistoricalRun,
    HistoricalStep, ManagedEgressProjection, PathMode, PolicyAttempt, PolicyContext,
    PolicyEvaluation, PolicyGap, PolicyStep, StepPhase, safe_identifier,
};
use anyhow::Result;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use transist_core::{CleanupPhaseState, StepExecutionRecord};
use transist_protocol::{
    CapabilityRequest, ExecutionRequest, IdentifierKind, NetworkAccessMode, RecipeStep,
    StepExecutionDescriptor, validate_identifier,
};
use transist_storage_local::inspection::RunEvidenceRead;

pub(in crate::application::runs) fn run_execution_policy(
    home: &Path,
    run_id: &str,
) -> Result<ExecutionPolicyReport> {
    let tree = read_run_tree(home, run_id)?;
    let broker = tree.managed_egress_summary();
    Ok(build_execution_policy(&tree, broker.as_ref()))
}

type BrokerAttempts<'a> = BTreeMap<(&'a str, &'a str, u32), &'a ManagedEgressAttempt>;

/// Projects a loaded tree and its already verified broker summary for show or export.
pub(in crate::application::runs) fn build_execution_policy(
    tree: &RunTreeEvidence,
    broker: Option<&ManagedEgressSummary>,
) -> ExecutionPolicyReport {
    let mut gaps: BTreeSet<_> = tree
        .gaps
        .iter()
        .map(|gap| PolicyGap {
            run_id: gap.run_id.clone(),
            step_id: gap.step_id.as_deref().and_then(safe_identifier),
            execution: gap.execution,
            source: label(gap.source),
            code: label(gap.code),
        })
        .collect();
    let broker = broker.filter(|summary| summary.run_id == tree.run_id);
    // Tree, recipe and execution read gaps already come from the loaded tree.
    // Aggregate overflow does not make the saved per-attempt counts unknown.
    gaps.extend(
        broker
            .into_iter()
            .flat_map(|summary| &summary.gaps)
            .filter(|gap| {
                gap.source == "broker"
                    && gap.code != "count_overflow"
                    && tree.nodes.contains_key(&gap.run_id)
            })
            .map(|gap| PolicyGap {
                run_id: gap.run_id.clone(),
                step_id: gap.step_id.as_deref().and_then(safe_identifier),
                execution: gap.execution,
                source: gap.source.clone(),
                code: gap.code.clone(),
            }),
    );
    let broker = broker
        .into_iter()
        .flat_map(|summary| &summary.attempts)
        .map(|attempt| {
            (
                (
                    attempt.run_id.as_str(),
                    attempt.step_id.as_str(),
                    attempt.execution,
                ),
                attempt,
            )
        })
        .collect();
    let runs = tree
        .nodes
        .get_key_value(&tree.run_id)
        .into_iter()
        .chain(tree.nodes.iter().filter(|(id, _)| **id != tree.run_id))
        .map(|(id, node)| historical_run(id, node, &broker, &mut gaps))
        .collect();
    let mut report = ExecutionPolicyReport::new(ExecutionPolicyView::Historical {
        run_id: tree.run_id.clone(),
        path_mode: PathMode::Exact,
        completeness: if gaps.is_empty() {
            Completeness::Complete
        } else {
            Completeness::Partial
        },
        gaps: gaps.into_iter().collect(),
        runs,
    });
    report.sort();
    report
}

fn historical_run(
    run_id: &str,
    node: &RunTreeNode,
    broker: &BrokerAttempts<'_>,
    gaps: &mut BTreeSet<PolicyGap>,
) -> HistoricalRun {
    let mut row = HistoricalRun {
        run_id: run_id.to_owned(),
        parent_run_id: node.parent_run_id.clone(),
        workflow_ref: None,
        context: PolicyContext::default(),
        steps: Vec::new(),
    };
    let Some(run) = &node.records else {
        return row;
    };
    let run_gap = |source, code| gap(run_id, None, None, source, code);
    row.workflow_ref = safe_identifier(&format!(
        "{}@{}",
        run.state.workflow_id, run.state.workflow_version
    ));
    row.context = saved_context(run, gaps);
    if !run.state.status.is_terminal()
        || run.state.cleanup.as_ref().is_some_and(|cleanup| {
            matches!(
                cleanup.state,
                CleanupPhaseState::Pending | CleanupPhaseState::Running
            )
        })
    {
        gaps.insert(run_gap("state", "not_finalized".to_owned()));
    }
    match &run.provenance {
        Ok((record, _)) if record.finalized_at_ms.is_none() => {
            gaps.insert(run_gap("provenance", "not_finalized".to_owned()));
        }
        Err(code) => {
            gaps.insert(run_gap("provenance", label(TransferGapCode::from(*code))));
        }
        _ => {}
    }
    gaps.extend(run.issues.iter().map(|issue| {
        gap(
            run_id,
            issue.step_id.as_deref(),
            issue.execution,
            "execution",
            label(TransferGapCode::from(issue.code)),
        )
    }));
    gaps.extend(
        run.executions
            .values()
            .flat_map(|records| records.values())
            .filter(|record| record.status == "interrupted")
            .map(|record| {
                gap(
                    run_id,
                    Some(&record.step_id),
                    Some(record.execution),
                    "execution",
                    "interrupted_execution",
                )
            }),
    );
    let recipe = match &run.recipe {
        Ok(recipe) => recipe,
        Err(code) => {
            gaps.insert(run_gap("recipe", label(TransferGapCode::from(*code))));
            return row;
        }
    };
    let mut definitions = BTreeMap::new();
    let mut duplicates = BTreeSet::new();
    for (definition, phase) in recipe
        .steps
        .iter()
        .map(|step| (step, StepPhase::Main))
        .chain(
            recipe
                .cleanup
                .iter()
                .map(|cleanup| (&cleanup.step, StepPhase::Cleanup)),
        )
    {
        if definitions
            .insert(definition.id.as_str(), (definition, phase))
            .is_some()
        {
            duplicates.insert(definition.id.as_str());
        }
    }
    for (id, (definition, phase)) in definitions {
        if duplicates.contains(id) || validate_identifier(IdentifierKind::StepId, id).is_err() {
            gaps.insert(gap(run_id, Some(id), None, "recipe", "invalid_record"));
            continue;
        }
        let Some(step) = recipe_step(recipe, definition, id, phase) else {
            continue;
        };
        let attempts = run
            .executions
            .get(id)
            .into_iter()
            .flat_map(|records| records.values())
            .map(|record| {
                historical_attempt(
                    &run.state.workflow_id,
                    row.context.local_only_mode == Some(true),
                    definition,
                    &step,
                    record,
                    broker.get(&(run_id, id, record.execution)).copied(),
                    gaps,
                )
            })
            .collect();
        row.steps.push(HistoricalStep { step, attempts });
    }
    row
}

fn saved_context(run: &RunEvidenceRead, gaps: &mut BTreeSet<PolicyGap>) -> PolicyContext {
    let state_flags = run.state_mode;
    let provenance = run.provenance.as_ref().ok();
    let provenance_flags = provenance.map(|(_, flags)| *flags);
    let mut recording_gaps = BTreeSet::new();
    let (mode, _) = recording_mode(
        &run.state.run_id,
        state_flags,
        provenance_flags,
        &mut recording_gaps,
    );
    let recording_conflict = recording_gaps
        .iter()
        .any(|gap| gap.code == TransferGapCode::ModeConflict);
    let flags = provenance_flags.unwrap_or_default();
    let mut conflict = recording_conflict;
    let local_only_mode = agree(
        state_flags.local_only_mode,
        flags.local_only_mode,
        &mut conflict,
    );
    let trusted_execution_mode = agree(
        state_flags.trusted_execution_mode,
        flags.trusted_execution_mode,
        &mut conflict,
    );
    let transfer_recording =
        if provenance.is_some() && state_flags.transfer_recording != flags.transfer_recording {
            None
        } else {
            state_flags
                .transfer_recording
                .or(flags.transfer_recording)
                .map(label)
        };
    let record = provenance.map(|(record, _)| record);
    // Typed legacy posture defaults are "unknown". Treat them as absent.
    let runtime_mode = agree(
        known(&run.state.runtime_mode, &["standalone", "governed"]),
        record.and_then(|r| known(&r.runtime_mode, &["standalone", "governed"])),
        &mut conflict,
    );
    let profiles = ["allowlist", "permissive", "deny_all"];
    let policy_profile = agree(
        known(&run.state.policy_profile, &profiles),
        record.and_then(|r| known(&r.policy_profile, &profiles)),
        &mut conflict,
    );
    let enforcement = ["enforced", "bypassed"];
    let capability_enforcement = agree(
        known(&run.state.capability_enforcement, &enforcement),
        record.and_then(|r| known(&r.capability_enforcement, &enforcement)),
        &mut conflict,
    );
    let trust_decision = saved_trust_decision(run, &mut conflict);
    if conflict {
        gaps.insert(gap(
            &run.state.run_id,
            None,
            None,
            "recording",
            "mode_conflict",
        ));
    }
    PolicyContext {
        runtime_mode,
        policy_profile,
        capability_enforcement,
        trusted_execution_mode: trusted_execution_mode
            .map(|enabled| if enabled { "enabled" } else { "disabled" }.to_owned()),
        trust_decision,
        local_only_mode,
        transfer_recording,
        recording_mode: (mode != TransferRecordingMode::Unknown).then(|| label(mode)),
    }
}

fn saved_trust_decision(run: &RunEvidenceRead, conflict: &mut bool) -> Option<String> {
    let subject_codes = ["verified", "denied", "bypassed", "not_verified"];
    let subject = run
        .provenance
        .as_ref()
        .ok()
        .and_then(|(record, _)| known(&record.workflow_trust_decision, &subject_codes));
    let Some(trust) = &run.state.trust_decision else {
        return subject;
    };
    if trust.run_id != run.state.run_id
        || trust.workflow.id != run.state.workflow_id
        || trust.workflow.version != run.state.workflow_version
        || known(&trust.workflow.trust_decision, &subject_codes)
            .zip(subject)
            .is_some_and(|(state, provenance)| state != provenance)
    {
        *conflict = true;
        return None;
    }
    known(&trust.decision, &["allowed", "denied", "bypassed"])
}

fn known(value: &str, allowed: &[&str]) -> Option<String> {
    allowed.contains(&value).then(|| value.to_owned())
}

fn agree<T: PartialEq>(state: Option<T>, provenance: Option<T>, conflict: &mut bool) -> Option<T> {
    if matches!((&state, &provenance), (Some(left), Some(right)) if left != right) {
        *conflict = true;
        None
    } else {
        state.or(provenance)
    }
}

fn historical_attempt(
    workflow_id: &str,
    local_only: bool,
    definition: &RecipeStep,
    step: &PolicyStep,
    record: &StepExecutionRecord,
    broker: Option<&ManagedEgressAttempt>,
    gaps: &mut BTreeSet<PolicyGap>,
) -> PolicyAttempt {
    let attempt_gap = |source, code| {
        gap(
            &record.run_id,
            Some(&record.step_id),
            Some(record.execution),
            source,
            code,
        )
    };
    let mut attempt = PolicyAttempt {
        execution: record.execution,
        status: safe_identifier(&record.status).unwrap_or_else(|| "unknown".to_owned()),
        evaluation: PolicyEvaluation::default(),
        managed_egress: None,
    };
    let Some(request) = &record.request else {
        gaps.insert(attempt_gap("request", "missing_record"));
        return attempt;
    };
    let StepExecutionDescriptor::Invoke {
        adapter, action, ..
    } = &definition.execution
    else {
        unreachable!("only invokes have a policy row")
    };
    if request.run_id != record.run_id
        || request.workflow_id != workflow_id
        || request.step.id != record.step_id
        || request.step.execution != record.execution
        || request.adapter_kind != *adapter
        || request.action != *action
    {
        gaps.insert(attempt_gap("request", "invalid_record"));
        return attempt;
    }
    let mut evaluation = request_evaluation(request);
    evaluation.changes = changes(step, &evaluation.effective, local_only);
    evaluation.grants = saved_grants(request);
    let managed = |pair: &crate::execution_policy::PolicyPair| {
        pair.network
            .as_ref()
            .is_some_and(|network| network.policy.mode == NetworkAccessMode::Managed)
    };
    if let Some(broker) = broker {
        attempt.managed_egress = Some(ManagedEgressProjection {
            backend: broker.backend,
            connected_by_pair: broker.connected_by_pair.clone(),
            denials: broker.denied_by_reason,
            diagnostics: broker.diagnostics.clone(),
        });
    } else if managed(&step.resolved) || managed(&evaluation.effective) {
        gaps.insert(attempt_gap("broker", "missing_record"));
    }
    attempt.evaluation = evaluation;
    attempt
}

fn saved_grants(request: &ExecutionRequest) -> Vec<crate::execution_policy::PolicyGrant> {
    let evaluated =
        Vec::<CapabilityRequest>::deserialize(&request.policy["requested_capabilities"]).ok();
    let granted =
        Vec::<CapabilityRequest>::deserialize(&request.policy["granted_capabilities"]).ok();
    let requests: BTreeSet<_> = request
        .requested_capabilities
        .iter()
        .chain(evaluated.iter().flatten())
        .cloned()
        .collect();
    grants(
        &requests.into_iter().collect::<Vec<_>>(),
        |request| match &granted {
            Some(granted) if granted.iter().any(|grant| grant.grants(request)) => {
                GrantCoverage::Granted
            }
            Some(_)
                if evaluated
                    .as_ref()
                    .is_some_and(|requests| requests.contains(request)) =>
            {
                GrantCoverage::Missing
            }
            _ => GrantCoverage::Unknown,
        },
    )
}

fn gap(
    run_id: &str,
    step_id: Option<&str>,
    execution: Option<u32>,
    source: &str,
    code: impl Into<String>,
) -> PolicyGap {
    PolicyGap {
        run_id: run_id.to_owned(),
        step_id: step_id.and_then(safe_identifier),
        execution,
        source: source.to_owned(),
        code: code.into(),
    }
}
