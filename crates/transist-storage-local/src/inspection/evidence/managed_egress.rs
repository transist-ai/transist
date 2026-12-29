// SPDX-License-Identifier: MPL-2.0
//! Read-only inspection of broker evidence committed by managed invokes.

use super::{EvidenceReadCode, ExecutionReadIssue, RunEvidenceRead};
use crate::run_paths::runs_root;
use crate::run_store::bytes_digest;
use anyhow::ensure;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use transist_core::StepExecutionRecord;
use transist_core::ports::ManagedEgressEvidence;
use transist_protocol::{
    AdapterKind, CapabilityName, CapabilityRequest, IdentifierKind, NetworkAccessMode,
    NetworkPolicy, Recipe, RecipeStep, StepExecutionDescriptor, validate_identifier,
};

const RUNTIME_EVIDENCE: &str = "transist_runtime_invoke_evidence.json";

/// One managed attempt identified in the checked execution history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedAttemptRead {
    /// Step that owns the attempt.
    pub step_id: String,
    /// One-based execution ordinal.
    pub execution: u32,
    /// Verified evidence, including valid evidence marked incomplete.
    pub evidence: Option<ManagedEgressEvidence>,
}

/// Managed broker evidence and gaps for one run.
#[derive(Debug, Default)]
pub struct ManagedEgressScan {
    /// Known attempts, ordered by step and execution.
    pub attempts: Vec<ManagedAttemptRead>,
    /// Gaps in the recipe, history, or broker evidence. A gap in execution
    /// history can mark the start of a missing range.
    pub issues: Vec<ExecutionReadIssue>,
}

#[derive(Deserialize)]
struct RuntimeEvidence {
    schema: String,
    run_id: String,
    workflow_id: String,
    step_id: String,
    execution: u32,
    invoke_id: String,
    adapter_kind: AdapterKind,
    action: String,
    managed_egress: Option<ManagedEgressEvidence>,
}

impl RunEvidenceRead {
    /// Reads canonical broker evidence for pinned managed invokes, including cleanup.
    ///
    /// Only a checked execution record can commit evidence. Reads stay beneath
    /// the run anchor and do not depend on external-transfer recording.
    pub fn scan_managed_egress(&self) -> ManagedEgressScan {
        let mut scan = ManagedEgressScan::default();
        let recipe = match &self.recipe {
            Ok(recipe) => recipe,
            Err(code) => {
                scan.issues.push(read_issue(None, None, *code));
                return scan;
            }
        };
        let mut steps = BTreeMap::<&str, Vec<&RecipeStep>>::new();
        // A contained run owns its own recipe and history.
        for step in recipe
            .steps
            .iter()
            .chain(recipe.cleanup.iter().map(|cleanup| &cleanup.step))
        {
            steps.entry(&step.id).or_default().push(step);
        }
        steps.retain(|_, definitions| definitions.iter().any(|step| is_managed_step(step)));
        let mut attempts = BTreeMap::new();
        for issue in &self.issues {
            if issue.step_id.is_none() && !steps.is_empty() {
                scan.issues.push(issue.clone());
            }
            let Some((step_id, _)) = issue
                .step_id
                .as_deref()
                .and_then(|step_id| steps.get_key_value(step_id))
            else {
                continue;
            };
            if let Some(execution) = issue.execution {
                attempts.insert((*step_id, execution), None);
            }
            scan.issues.push(issue.clone());
        }
        for (step_id, definitions) in steps {
            if validate_identifier(IdentifierKind::StepId, step_id).is_err() {
                scan.issues
                    .push(read_issue(None, None, EvidenceReadCode::InvalidRecord));
                continue;
            }
            let pinned = match definitions.as_slice() {
                [step] => PinnedManagedStep::read(recipe, step).ok(),
                _ => None,
            };
            if pinned.is_none() {
                scan.issues.push(read_issue(
                    Some(step_id),
                    None,
                    EvidenceReadCode::InvalidRecord,
                ));
            }
            for (&execution, record) in self.executions.get(step_id).into_iter().flatten() {
                let evidence = match &pinned {
                    Some(pinned) => self.read_managed_attempt(record, pinned),
                    None => Err(EvidenceReadCode::InvalidRecord),
                };
                let evidence = match evidence {
                    Ok(evidence) => Some(evidence),
                    Err(code) => {
                        scan.issues
                            .push(read_issue(Some(step_id), Some(execution), code));
                        None
                    }
                };
                attempts.insert((step_id, execution), evidence);
            }
        }
        scan.attempts = attempts
            .into_iter()
            .map(|((step_id, execution), evidence)| ManagedAttemptRead {
                step_id: step_id.to_string(),
                execution,
                evidence,
            })
            .collect();
        scan
    }

    fn read_managed_attempt(
        &self,
        record: &StepExecutionRecord,
        pinned: &PinnedManagedStep<'_>,
    ) -> Result<ManagedEgressEvidence, EvidenceReadCode> {
        let request = record
            .request
            .as_ref()
            .ok_or(EvidenceReadCode::MissingRecord)?;
        let result = record
            .result
            .as_ref()
            .ok_or(EvidenceReadCode::MissingRecord)?;
        if request.run_id != record.run_id
            || request.workflow_id != self.state.workflow_id
            || request.step.id != record.step_id
            || request.step.execution != record.execution
            || request.invoke_id.is_empty()
            || request.adapter_kind != pinned.adapter
            || request.action != pinned.action
            || request.policy.get("network") != Some(&pinned.request_policy)
            || !has_exact_tunnels(&request.requested_capabilities, &pinned.tunnels)
        {
            return Err(EvidenceReadCode::InvalidRecord);
        }
        // A failure created by the kernel after dispatch can carry a synthetic
        // ID. The broker evidence still has to match the saved invoke request.
        let synthetic_failure = result.status == "failed"
            && record.status == "failed"
            && result.invoke_id
                == format!(
                    "failed_{}_{}_{}",
                    record.run_id, record.step_id, record.execution
                );
        if result.run_id != request.run_id
            || result.step_id != request.step.id
            || result.execution != request.step.execution
            || (result.invoke_id != request.invoke_id && !synthetic_failure)
        {
            return Err(EvidenceReadCode::InvalidRecord);
        }

        let relative = format!(
            "artifacts/{}/execution_{:03}/evidence/{RUNTIME_EVIDENCE}",
            record.step_id, record.execution
        );
        let relative = Path::new(&relative);
        let run_path = self
            .locator
            .relative_path_buf()
            .map_err(|_| EvidenceReadCode::InvalidRecord)?;
        let suffix = runs_root(Path::new("")).join(run_path).join(relative);
        let expected = self.home.join(&suffix);
        let mut refs = result.evidence.iter().filter(|reference| {
            let path = Path::new(&reference.path);
            !reference
                .path
                .split(std::path::is_separator)
                .any(|part| matches!(part, "." | ".."))
                && (path == relative
                    || path == expected
                    // A moved home keeps its old file references.
                    || (path.is_absolute() && path.ends_with(&suffix)))
        });
        let reference = refs.next().ok_or(EvidenceReadCode::MissingRecord)?;
        if refs.next().is_some() {
            return Err(EvidenceReadCode::InvalidRecord);
        }
        let raw = self
            .anchor
            .read_regular_bounded(relative, reference.bytes, true)
            .map_err(|error| EvidenceReadCode::from_error(&error))?;
        if raw.len() as u64 != reference.bytes || bytes_digest(&raw) != reference.sha256 {
            return Err(EvidenceReadCode::InvalidRecord);
        }
        let runtime: RuntimeEvidence =
            serde_json::from_slice(&raw).map_err(|_| EvidenceReadCode::InvalidRecord)?;
        if runtime.schema != "transist.runtime.invoke_evidence.v1"
            || runtime.run_id != request.run_id
            || runtime.workflow_id != request.workflow_id
            || runtime.step_id != request.step.id
            || runtime.execution != request.step.execution
            || runtime.invoke_id != request.invoke_id
            || runtime.adapter_kind != pinned.adapter
            || runtime.action != pinned.action
        {
            return Err(EvidenceReadCode::InvalidRecord);
        }
        let evidence = runtime
            .managed_egress
            .ok_or(EvidenceReadCode::MissingRecord)?;
        if evidence
            .diagnostics
            .as_ref()
            .is_some_and(|d| !d.valid_for(&pinned.pairs, evidence.denied_by_reason))
        {
            return Err(EvidenceReadCode::InvalidRecord);
        }
        if evidence
            .connected_by_pair
            .iter()
            .map(|pair| (pair.host.as_str(), pair.port))
            .ne(pinned
                .pairs
                .iter()
                .map(|(host, port)| (host.as_str(), *port)))
        {
            return Err(EvidenceReadCode::InvalidRecord);
        }
        Ok(evidence)
    }
}

struct PinnedManagedStep<'a> {
    adapter: AdapterKind,
    action: &'a str,
    request_policy: serde_json::Value,
    pairs: Vec<(String, u16)>,
    tunnels: Vec<CapabilityRequest>,
}

impl<'a> PinnedManagedStep<'a> {
    fn read(recipe: &Recipe, step: &'a RecipeStep) -> anyhow::Result<Self> {
        let StepExecutionDescriptor::Invoke {
            adapter, action, ..
        } = &step.execution
        else {
            anyhow::bail!("managed step is not an invoke");
        };
        let declared = step
            .network_policy
            .as_ref()
            .filter(|policy| policy.mode == NetworkAccessMode::Managed);
        let (network, source) = NetworkPolicy::resolve(None, None, declared);
        ensure!(
            declared.is_some()
                && matches!(adapter, AdapterKind::Process | AdapterKind::Mcp)
                && recipe
                    .network_policy
                    .as_ref()
                    .is_none_or(NetworkPolicy::is_default)
                && step.effective_network_policy_source == Some(source)
                && step.effective_network_policy == network,
            "invalid pinned managed network policy"
        );
        let tunnels = network.tunnel_capabilities().map_err(anyhow::Error::msg)?;
        ensure!(
            recipe.capabilities_persisted
                && recipe
                    .capabilities
                    .get(&step.id)
                    .is_some_and(|requests| has_exact_tunnels(requests, &tunnels)),
            "invalid pinned managed tunnels"
        );
        let pairs = network.managed_pairs();
        let request_policy = json!({
            "source": source,
            "mode": network.mode,
            "allow_hosts": network.allow_hosts,
            "allow_ports": network.allow_ports,
            "tls_required": network.tls_required,
            "max_redirects": network.max_redirects,
        });
        Ok(Self {
            adapter: *adapter,
            action,
            request_policy,
            pairs,
            tunnels,
        })
    }
}

fn is_managed_step(step: &RecipeStep) -> bool {
    step.effective_network_policy.mode == NetworkAccessMode::Managed
        || step
            .network_policy
            .as_ref()
            .is_some_and(|policy| policy.mode == NetworkAccessMode::Managed)
}

fn has_exact_tunnels(requests: &[CapabilityRequest], expected: &[CapabilityRequest]) -> bool {
    requests
        .iter()
        .filter(|request| request.capability == CapabilityName::Network)
        .eq(expected)
}

fn read_issue(
    step_id: Option<&str>,
    execution: Option<u32>,
    code: EvidenceReadCode,
) -> ExecutionReadIssue {
    ExecutionReadIssue {
        step_id: step_id.map(str::to_owned),
        execution,
        code,
    }
}
