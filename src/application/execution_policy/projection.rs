// SPDX-License-Identifier: MPL-2.0
//! Policy fields shared by static validation and saved-evidence inspection.

use super::*;
use transist_protocol::{
    CapabilityName, CapabilityRequest, ExecutionRequest, FilesystemPolicySource, NetworkAccessMode,
    NetworkPolicySource, Recipe, RecipeStep, StepExecutionDescriptor,
};

/// Keep root-relative paths made of safe step IDs.
pub(crate) fn safe_step_path(path: &str) -> Option<String> {
    path.strip_suffix('/')
        .unwrap_or(path)
        .split('/')
        .all(|id| !matches!(id, "." | "..") && safe_identifier(id).is_some())
        .then(|| path.to_owned())
}

fn safe_path(path: &str) -> Option<String> {
    ((std::path::Path::new(path).is_absolute() || path.starts_with("~/"))
        && !path.chars().any(char::is_control))
    .then(|| path.to_owned())
}

fn filesystem(policy: &FilesystemPolicy, root: Option<&str>) -> FilesystemProjection {
    let mut projection = FilesystemProjection::from_policy(policy, root.and_then(safe_path));
    projection
        .read_allow_paths
        .retain(|path| safe_path(path).is_some());
    projection
        .write_allow_paths
        .retain(|path| safe_path(path).is_some());
    projection
}

fn overrides(network: Option<&NetworkPolicy>, fs: Option<&FilesystemPolicy>) -> PolicyOverrides {
    PolicyOverrides {
        network: network.map(NetworkProjection::from_policy),
        filesystem: fs.map(|policy| filesystem(policy, None)),
    }
}

/// Project one bound or saved invoke without loading settings or resolving paths.
pub(crate) fn recipe_step(
    recipe: &Recipe,
    step: &RecipeStep,
    path: &str,
    phase: StepPhase,
) -> Option<PolicyStep> {
    let StepExecutionDescriptor::Invoke {
        adapter,
        plugin_id,
        plugin,
        plugin_version,
        action,
        ..
    } = &step.execution
    else {
        return None;
    };
    let network_source = step
        .effective_network_policy_source
        .map(|source| match source {
            NetworkPolicySource::Builtin => "builtin",
            NetworkPolicySource::Global => "global",
            NetworkPolicySource::Workflow => "workflow",
            NetworkPolicySource::Step => "step",
        });
    let filesystem_source = step
        .effective_filesystem_policy_source
        .map(|source| match source {
            FilesystemPolicySource::Builtin => "builtin",
            FilesystemPolicySource::Global => "global",
            FilesystemPolicySource::Workflow => "workflow",
            FilesystemPolicySource::Step => "step",
        });
    Some(PolicyStep {
        step_path: safe_step_path(path)?,
        phase,
        adapter: Some(adapter.as_str().to_owned()),
        plugin_id: safe_identifier(plugin_id.as_deref().unwrap_or(plugin)),
        plugin_version: plugin_version.as_deref().and_then(safe_identifier),
        action: safe_identifier(action),
        requested: RequestedPolicy {
            workflow: overrides(
                recipe.network_policy.as_ref(),
                recipe.filesystem_policy.as_ref(),
            ),
            step: overrides(
                step.network_policy.as_ref(),
                step.filesystem_policy.as_ref(),
            ),
            workspace: recipe
                .workspace
                .as_ref()
                .map(|binding| WorkspaceDeclaration {
                    path: safe_path(&binding.path),
                    access: Some(binding.access),
                }),
        },
        resolved: PolicyPair {
            network: (network_source.is_some() || !step.effective_network_policy.is_default())
                .then(|| SourcedNetwork {
                    source: network_source.map(str::to_owned),
                    policy: NetworkProjection::from_policy(&step.effective_network_policy),
                }),
            filesystem: (filesystem_source.is_some()
                || !step.effective_filesystem_policy.is_default())
            .then(|| SourcedFilesystem {
                source: filesystem_source.map(str::to_owned),
                policy: {
                    let mut policy = filesystem(&step.effective_filesystem_policy, None);
                    if filesystem_source == Some("builtin") && policy.workspace_access.is_none() {
                        policy.workspace_access = Some(WorkspaceAccessMode::Full);
                    }
                    policy
                },
            }),
        },
    })
}

fn policy_source(policy: &serde_json::Value) -> Option<String> {
    match policy.get("source")?.as_str()? {
        source @ ("builtin" | "global" | "workflow" | "step") => Some(source.to_owned()),
        _ => None,
    }
}

/// Read only policy and provider fields from a static or saved request.
pub(crate) fn request_evaluation(request: &ExecutionRequest) -> PolicyEvaluation {
    let network = &request.policy["network"];
    let fs = &request.policy["filesystem"];
    PolicyEvaluation {
        provider_kind: request.metadata["provider_kind"]
            .as_str()
            .and_then(provider_kind),
        effective: PolicyPair {
            network: network
                .get("mode")
                .and_then(|_| NetworkPolicy::deserialize(network).ok())
                .map(|policy| SourcedNetwork {
                    source: policy_source(network),
                    policy: NetworkProjection::from_policy(&policy),
                }),
            filesystem: FilesystemPolicy::deserialize(fs)
                .ok()
                .map(|policy| SourcedFilesystem {
                    source: policy_source(fs),
                    policy: {
                        let mut projection = filesystem(&policy, fs["workspace_root"].as_str());
                        if policy_source(fs).as_deref() == Some("builtin")
                            && fs
                                .get("workspace_access")
                                .is_some_and(|access| access.is_null())
                        {
                            projection.workspace_access = Some(WorkspaceAccessMode::Full);
                        }
                        projection
                    },
                }),
        },
        denial_reason: request.policy["denial_reason"]
            .as_str()
            .and_then(safe_identifier),
        ..Default::default()
    }
}

/// Provider kinds come from explicit request or capability evidence.
pub(crate) fn provider_kind(kind: &str) -> Option<String> {
    matches!(kind, "local" | "external").then(|| kind.to_owned())
}

/// Keep only filesystem and network requests and their separately determined coverage.
pub(crate) fn grants(
    requests: &[CapabilityRequest],
    coverage: impl Fn(&CapabilityRequest) -> GrantCoverage,
) -> Vec<PolicyGrant> {
    requests
        .iter()
        .filter_map(|request| {
            let (resource, allowed_operations): (_, &[&str]) = match request.capability {
                CapabilityName::Filesystem => {
                    let resource = match request.resource.split_once("://") {
                        Some(("file" | "workspace", path)) if safe_path(path).is_some() => {
                            Some(request.resource.clone())
                        }
                        Some(("run", "artifacts" | "evidence")) => Some(request.resource.clone()),
                        _ => None,
                    };
                    (
                        resource,
                        &["list", "read", "create", "write", "delete", "rename"],
                    )
                }
                CapabilityName::Network => (
                    safe_origin(&request.resource),
                    &["connect", "redirect", "tunnel"],
                ),
                _ => return None,
            };
            Some(PolicyGrant {
                capability: request.capability.as_str().to_owned(),
                resource,
                operations: request
                    .operations
                    .iter()
                    .filter(|op| allowed_operations.contains(&op.as_str()))
                    .cloned()
                    .collect(),
                coverage: coverage(request),
            })
        })
        .collect()
}

/// Compare known declarations, resolution and request policy without recomputing it.
pub(crate) fn changes(step: &PolicyStep, effective: &PolicyPair, local_only: bool) -> Vec<String> {
    let mut changes = Vec::new();
    if local_only
        && let (Some(resolved), Some(effective)) = (&step.resolved.network, &effective.network)
        && resolved.policy.mode != effective.policy.mode
        && effective.policy.mode == NetworkAccessMode::Loopback
    {
        changes.push("local_only_ceiling".to_owned());
    }
    if let Some(resolved) = &step.resolved.filesystem {
        let declared_step = step.requested.step.filesystem.as_ref();
        let declared_workflow = step.requested.workflow.filesystem.as_ref();
        let declared_access = declared_step
            .and_then(|fs| fs.workspace_access)
            .or_else(|| declared_workflow.and_then(|fs| fs.workspace_access));
        if resolved.policy.workspace_access == Some(WorkspaceAccessMode::ReadOnly)
            && (declared_access == Some(WorkspaceAccessMode::Full)
                || (declared_access.is_none()
                    && step.requested.workspace.as_ref().and_then(|ws| ws.access)
                        == Some(WorkspaceAccessMode::ReadOnly)))
        {
            changes.push("workspace_read_only_ceiling".to_owned());
        }
        if declared_step
            .filter(|fs| !fs.read_allow_paths.is_empty() || !fs.write_allow_paths.is_empty())
            .or(declared_workflow)
            .is_some_and(|fs| {
                fs.read_allow_paths != resolved.policy.read_allow_paths
                    || fs.write_allow_paths != resolved.policy.write_allow_paths
            })
        {
            changes.push("merged_external_paths".to_owned());
        }
    }
    changes
}
