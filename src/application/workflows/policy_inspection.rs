// SPDX-License-Identifier: MPL-2.0
//! Opt-in observations from ordinary static workflow validation.

use super::{ValidationStatus, WorkflowReadinessStatus};
use crate::application::execution_policy::{projection, *};
use std::collections::{BTreeMap, BTreeSet};
use transist_protocol::{
    AdapterKind, CapabilityName, CapabilityRequest, NetworkAccessMode, Recipe, RecipeStep,
    StepExecutionDescriptor,
};

#[derive(Default)]
pub(super) struct PolicyInspection {
    pub(super) checks: Vec<PolicyCheck>,
    pub(super) steps: BTreeMap<String, ProspectiveStep>,
    managed_support: BTreeMap<AdapterKind, bool>,
}

impl PolicyInspection {
    pub(super) fn record<'a>(
        &mut self,
        code: &str,
        status: ValidationStatus,
        paths: impl IntoIterator<Item = &'a str>,
    ) {
        let Some(code) = safe_identifier(code) else {
            return;
        };
        let mut paths = paths.into_iter().peekable();
        if paths.peek().is_none() {
            self.checks.push(PolicyCheck {
                step_path: None,
                code,
                status,
            });
        } else {
            self.checks.extend(paths.map(|path| PolicyCheck {
                step_path: projection::safe_step_path(path),
                code: code.clone(),
                status,
            }));
        }
    }

    pub(super) fn managed_available(&mut self, adapter: AdapterKind) -> bool {
        *self
            .managed_support
            .entry(adapter)
            .or_insert_with(|| transist_adapters::managed_egress_available(adapter))
    }

    pub(super) fn add_invoke(
        &mut self,
        recipe: &Recipe,
        step: &RecipeStep,
        path: &str,
        phase: StepPhase,
        requests: &[CapabilityRequest],
    ) {
        if self.steps.contains_key(path) {
            return;
        }
        let StepExecutionDescriptor::Invoke { adapter, .. } = step.execution else {
            return;
        };
        let Some(step) = projection::recipe_step(recipe, step, path, phase) else {
            return;
        };
        let mut providers = requests
            .iter()
            .filter(|request| request.capability == CapabilityName::Provider);
        let provider_kind = providers
            .next()
            .filter(|_| providers.next().is_none())
            .and_then(|provider| projection::provider_kind(&provider.resource));
        let managed_available = self.managed_available(adapter);
        self.steps.insert(
            path.to_owned(),
            ProspectiveStep {
                step,
                current: PolicyEvaluation {
                    provider_kind,
                    grants: projection::grants(requests, |_| GrantCoverage::Unknown),
                    support: Some(PolicySupport {
                        os: Some(std::env::consts::OS.to_owned()),
                        arch: Some(std::env::consts::ARCH.to_owned()),
                        filesystem_workspace_boundary: Some("not_evaluated".to_owned()),
                        network_egress_boundary: Some("not_evaluated".to_owned()),
                        managed_egress_available: Some(managed_available),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            },
        );
    }

    // The existing network checks cover declaration-wide violations, even on
    // routes the bound input cannot reach. Add only those reporting rows here.
    pub(super) fn add_network_blockers(
        &mut self,
        recipe: &Recipe,
        prefix: &str,
        blocked: &BTreeSet<&str>,
    ) {
        for (step, phase) in recipe_steps(recipe) {
            let path = step_path(prefix, &step.id);
            if blocked.contains(path.as_str()) {
                let requests = recipe
                    .capabilities
                    .get(&step.id)
                    .map_or(&[][..], Vec::as_slice);
                self.add_invoke(recipe, step, &path, phase, requests);
            }
            if let StepExecutionDescriptor::Subflow { recipe: child } = &step.execution {
                self.add_network_blockers(child, &path, blocked);
            }
        }
    }

    pub(super) fn finish(
        mut self,
        workflow: &str,
        validation_status: ValidationStatus,
        status: WorkflowReadinessStatus,
        context: PolicyContext,
    ) -> ExecutionPolicyReport {
        for check in &self.checks {
            let Some(row) = check
                .step_path
                .as_ref()
                .and_then(|path| self.steps.get_mut(path))
            else {
                continue;
            };
            if check.status == ValidationStatus::Failed && row.current.denial_reason.is_none() {
                row.current.denial_reason = Some(check.code.clone());
            }
            let Some(support) = &mut row.current.support else {
                continue;
            };
            let boundary = match check.code.as_str() {
                "filesystem_workspace_boundary" => &mut support.filesystem_workspace_boundary,
                "network_egress_boundary" => &mut support.network_egress_boundary,
                _ => continue,
            };
            let status = match check.status {
                ValidationStatus::Passed => "passed",
                ValidationStatus::Failed => "failed",
                _ => "not_evaluated",
            };
            if boundary.as_deref() != Some("failed") {
                *boundary = Some(status.to_owned());
            }
        }
        let steps = self
            .steps
            .into_values()
            .map(|mut row| {
                row.current.changes = projection::changes(
                    &row.step,
                    &row.current.effective,
                    context.local_only_mode == Some(true),
                );
                set_limits(&mut row);
                row
            })
            .collect();
        let mut report = ExecutionPolicyReport::new(ExecutionPolicyView::Prospective {
            workflow_ref: safe_identifier(workflow).unwrap_or_else(|| "unknown".to_owned()),
            path_mode: PathMode::Exact,
            evaluation_mode: EvaluationMode::Validation,
            run_created: false,
            validation_status,
            status: match status {
                WorkflowReadinessStatus::Ready => "ready",
                WorkflowReadinessStatus::NotReady => "not_ready",
                WorkflowReadinessStatus::NotDeliverable => "not_deliverable",
                WorkflowReadinessStatus::InvalidDefinition => "invalid_definition",
            }
            .to_owned(),
            context: Box::new(context),
            checks: self.checks,
            steps,
        });
        report.sort();
        report
    }
}

pub(super) fn recipe_steps(recipe: &Recipe) -> impl Iterator<Item = (&RecipeStep, StepPhase)> {
    recipe
        .steps
        .iter()
        .map(|step| (step, StepPhase::Main))
        .chain(
            recipe
                .cleanup
                .iter()
                .map(|cleanup| (&cleanup.step, StepPhase::Cleanup)),
        )
}

pub(super) fn step_path(prefix: &str, id: &str) -> String {
    if prefix.is_empty() {
        id.to_owned()
    } else {
        format!("{prefix}/{id}")
    }
}

pub(super) fn new_run_context(local_only: bool) -> PolicyContext {
    PolicyContext {
        local_only_mode: Some(local_only),
        transfer_recording: Some("always".to_owned()),
        recording_mode: Some("enabled".to_owned()),
        ..Default::default()
    }
}

fn set_limits(row: &mut ProspectiveStep) {
    let Some(support) = &mut row.current.support else {
        return;
    };
    let adapter = row.step.adapter.as_deref();
    let network = row
        .current
        .effective
        .network
        .as_ref()
        .or(row.step.resolved.network.as_ref());
    let mode = network.map(|network| network.policy.mode);
    if adapter == Some("http") {
        support.limits.push("http_host_filtering".to_owned());
        return;
    }
    if !matches!(adapter, Some("process" | "mcp")) {
        return;
    }
    match mode {
        Some(NetworkAccessMode::Any) => support.limits.push("local_any_unrestricted".to_owned()),
        Some(NetworkAccessMode::Managed) => support.limits.push("managed_https_only".to_owned()),
        _ => {}
    }
    let strict_filesystem = row
        .current
        .effective
        .filesystem
        .as_ref()
        .or(row.step.resolved.filesystem.as_ref())
        .is_some();
    if cfg!(target_os = "macos") && strict_filesystem {
        support.limits.push("macos_same_user_reads".to_owned());
    }
    if cfg!(target_os = "linux") && strict_filesystem {
        support
            .limits
            .push("linux_existing_targets_required".to_owned());
    }
    if cfg!(target_os = "linux")
        && matches!(
            mode,
            Some(
                NetworkAccessMode::None | NetworkAccessMode::Loopback | NetworkAccessMode::Managed
            )
        )
    {
        support.limits.push("linux_launcher_required".to_owned());
    }
}
