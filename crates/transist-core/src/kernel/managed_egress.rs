// SPDX-License-Identifier: MPL-2.0
//! Network authority that must be fixed before binding any child inputs.

use crate::Redactor;
use crate::ports::{
    ExecutionInvocation, ExecutionPort, ManagedEgressEvidence, ManagedEgressPermit, PolicyDecision,
};
use anyhow::{Context, Result, bail};
use std::sync::{Arc, OnceLock};
use transist_protocol::{
    AdapterKind, CapabilityName, CapabilityRequest, ExecutionRequest, ExecutionResult, KernelValue,
    NetworkAccessMode, NetworkPolicy, NetworkPolicySource, Recipe, RecipeStep,
    StepExecutionDescriptor,
};

/// Detect a fresh declaration even under a partially resolved module call.
pub(super) fn needs_settings(recipe: &Recipe) -> bool {
    recipe.steps.iter().chain(recipe.cleanup.iter().map(|c| &c.step)).any(|step| {
        (step.effective_network_policy_source.is_none()
            && step.network_policy.as_ref().is_some_and(|p| p.mode == NetworkAccessMode::Managed))
            || matches!(&step.execution, StepExecutionDescriptor::Subflow { recipe } if needs_settings(recipe))
    })
}

/// Cross the host boundary only after the caller has checked grant, secret
/// delivery and the exact staged document revisions. Staging may change paths
/// but cannot change the approved network authority or attempt identity.
pub(super) fn dispatch(
    host: &dyn ExecutionPort,
    approved: &ExecutionRequest,
    invocation: &ExecutionInvocation,
    redactor: &mut Redactor,
    evidence: &mut Option<ManagedEgressEvidence>,
) -> Result<ExecutionResult> {
    let request = &invocation.request;
    let network = &approved.policy["network"];
    if network["mode"] != "managed" {
        return host.execute_step(invocation);
    }
    let policy: NetworkPolicy = serde_json::from_value(network.clone())?;
    let pairs = policy.managed_pairs();
    if pairs.is_empty()
        || !matches!(
            approved.adapter_kind,
            AdapterKind::Process | AdapterKind::Mcp
        )
        || network["source"] != "step"
        || approved.invoke_id != request.invoke_id
        || approved.adapter_kind != request.adapter_kind
        || approved.requested_capabilities != request.requested_capabilities
        || network != &request.policy["network"]
        || !host.supports_managed_execution(request.adapter_kind)
    {
        bail!("managed_egress_unavailable: managed invocation no longer matches authorization");
    }
    let url = Arc::new(OnceLock::new());
    let permit = ManagedEgressPermit::mint(approved, pairs.clone(), url.clone())?;
    redactor.register(permit.password());
    // Redactor also registers padded and unpadded Basic encodings.
    redactor.register(&format!("transist:{}", permit.password()));
    let response = host.execute_managed_step(invocation, permit);
    if let Some(url) = url.get() {
        redactor.register(url);
    }
    let mut response = response?;
    if let Some(details) = &mut response.evidence.diagnostics {
        if !details.valid_for(&pairs, response.evidence.denied_by_reason) {
            bail!("managed host returned invalid denial diagnostics");
        }
        // Even a syntactically valid DNS name can contain a runtime secret.
        details.denied_by_pair.retain(|pair| {
            if redactor.contains_secret(&format!("{}:{}", pair.host, pair.port))
                || redactor.contains_secret(&pair.host.replace('.', ""))
            {
                details.omitted += pair.count;
                false
            } else {
                true
            }
        });
    }
    if response
        .evidence
        .connected_by_pair
        .iter()
        .map(|count| (&count.host, count.port))
        .ne(pairs.iter().map(|(host, port)| (host, *port)))
    {
        bail!("managed host returned evidence for different destinations");
    }
    *evidence = Some(response.evidence);
    let mut result = response.result;
    if result.invoke_id != approved.invoke_id
        || result.run_id != approved.run_id
        || result.step_id != approved.step.id
        || result.execution != approved.step.execution
        || result.artifacts.iter().chain(&result.evidence).any(|file| {
            // Staging checks each relative name. Its private directory is
            // itself a redaction value, so do not scan the absolute path.
            std::path::Path::new(&file.path)
                .file_name()
                .is_some_and(|name| name == "transist_runtime_invoke_evidence.json")
        })
    {
        return Ok(super::execution_failed_result(
            approved,
            "invalid managed invoke response".into(),
        ));
    }
    // Redact before extracting diagnostics, sandbox events or any output keys.
    redactor.redact_execution_result(&mut result);
    Ok(result)
}

/// Check every scope, including cleanup and children with deferred inputs.
/// A saved step must still match its declaration. It never inherits new settings.
pub(super) fn pin(
    recipe: &mut Recipe,
    global: Option<&NetworkPolicy>,
    inherited: bool,
    prefix: &str,
) -> Result<()> {
    let defaults = recipe.network_policy.as_ref();
    if defaults.is_some_and(|p| p.mode == NetworkAccessMode::Managed) {
        bail!("managed_egress_invalid: {prefix}network cannot be a workflow or module default");
    }
    let conflict = inherited || defaults.is_some_and(|p| !p.is_default());
    for step in recipe
        .steps
        .iter_mut()
        .chain(recipe.cleanup.iter_mut().map(|c| &mut c.step))
    {
        let declared = step.network_policy.as_ref();
        if let Some(policy) = declared.filter(|p| p.mode == NetworkAccessMode::Managed) {
            let path = format!("{prefix}{}", step.id);
            if !matches!(
                step.execution,
                StepExecutionDescriptor::Invoke {
                    adapter: AdapterKind::Process | AdapterKind::Mcp,
                    ..
                }
            ) {
                bail!("managed_egress_invalid: {path} must be a process or MCP invoke");
            }
            policy
                .validate_managed()
                .map_err(|error| anyhow::anyhow!("managed_egress_invalid: {path}: {error}"))?;
            if conflict
                || (step.effective_network_policy_source.is_none()
                    && global.is_some_and(|p| !p.is_default()))
            {
                bail!("managed_egress_invalid: {path} conflicts with an enclosing network policy");
            }
            let (expected, source) = NetworkPolicy::resolve(None, None, declared);
            if let Some(saved) = step.effective_network_policy_source {
                if saved != NetworkPolicySource::Step || step.effective_network_policy != expected {
                    bail!("managed_egress_invalid: {path} does not match the pinned policy");
                }
            } else if recipe.capabilities_persisted {
                bail!("managed_egress_invalid: {path} is missing the pinned network policy");
            } else {
                step.effective_network_policy = expected;
                step.effective_network_policy_source = Some(source);
            }
        } else if step.effective_network_policy.mode == NetworkAccessMode::Managed {
            bail!(
                "managed_egress_invalid: {prefix}{} requires an explicit declaration",
                step.id
            );
        }
        if let StepExecutionDescriptor::Subflow { recipe: child } = &mut step.execution {
            pin(
                child,
                global,
                conflict || declared.is_some_and(|p| !p.is_default()),
                &format!("{prefix}{}/", step.id),
            )?;
        }
    }
    Ok(())
}

/// Lists pinned managed steps by path, including nested invokes and cleanup.
pub fn managed_invokes(recipe: &Recipe) -> Vec<(String, &RecipeStep)> {
    fn collect<'a>(recipe: &'a Recipe, prefix: &str, result: &mut Vec<(String, &'a RecipeStep)>) {
        for step in recipe
            .steps
            .iter()
            .chain(recipe.cleanup.iter().map(|c| &c.step))
        {
            if step.effective_network_policy.mode == NetworkAccessMode::Managed {
                result.push((format!("{prefix}{}", step.id), step));
            }
            if let StepExecutionDescriptor::Subflow { recipe: child } = &step.execution {
                collect(child, &format!("{prefix}{}/", step.id), result);
            }
        }
    }
    let mut result = Vec::new();
    collect(recipe, "", &mut result);
    result
}

/// Check saved tunnel grants before recalculating any part of a replayed recipe.
pub(super) fn check_saved(recipe: &Recipe, local_only: bool) -> Result<()> {
    for (path, step) in managed_invokes(recipe) {
        if local_only {
            bail!("managed_egress_local_only: step '{path}'");
        }
        let saved = super::persisted_capabilities_for_step(recipe, &path, None)
            .with_context(|| format!("capability_not_granted: {path}"))?;
        let expected = step
            .effective_network_policy
            .tunnel_capabilities()
            .map_err(anyhow::Error::msg)?;
        if expected.is_empty()
            || saved
                .iter()
                .filter(|r| r.capability == CapabilityName::Network)
                .ne(&expected)
        {
            bail!("capability_not_granted: missing or mismatched pinned tunnels for '{path}'");
        }
    }
    Ok(())
}

/// Verify the policy port's proof, even when it returns an allow decision.
/// A permissive port or missing payload must never grant a managed tunnel.
fn check_grants(
    step: &RecipeStep,
    requested: &[CapabilityRequest],
    mut decision: PolicyDecision,
) -> PolicyDecision {
    let network = &step.effective_network_policy;
    if network.mode != NetworkAccessMode::Managed || !decision.allowed {
        return decision;
    }
    let verified = || -> Option<()> {
        let expected = network.tunnel_capabilities().ok()?;
        if expected.is_empty()
            || requested
                .iter()
                .filter(|r| r.capability == CapabilityName::Network)
                .ne(&expected)
        {
            return None;
        }
        let KernelValue::Object(payload) = &decision.payload else {
            return None;
        };
        let proof = KernelValue::from_json(serde_json::to_value(requested).ok()?);
        // The allowlist returns the covered requests, not the operator's broader grants.
        (matches!(payload.get("policy_profile"), Some(KernelValue::String(profile)) if profile == "allowlist")
            && matches!(payload.get("policy_id"), Some(KernelValue::String(id)) if !id.is_empty())
            && payload.get("requested_capabilities") == Some(&proof)
            && payload.get("granted_capabilities") == Some(&proof)
            && !payload.contains_key("denial_reason"))
            .then_some(())
    };
    if verified().is_none() {
        decision.allowed = false;
        decision.reason_code = Some("capability_not_granted".into());
        decision.message = Some("managed egress requires exact allowlist grants".into());
    }
    decision
}

fn supported(services: &super::RuntimeServices, adapter: AdapterKind) -> bool {
    services.preflight.supports_managed_preflight(adapter)
        && services.execution.supports_managed_execution(adapter)
}

/// Recheck both host ports before a probe, secret lookup or dispatch.
pub(super) fn check_decision(
    services: &super::RuntimeServices,
    step: &RecipeStep,
    requested: &[CapabilityRequest],
    decision: PolicyDecision,
) -> PolicyDecision {
    let mut decision = check_grants(step, requested, decision);
    if decision.allowed
        && step.effective_network_policy.mode == NetworkAccessMode::Managed
        && !matches!(step.execution, StepExecutionDescriptor::Invoke { adapter, .. } if supported(services, adapter))
    {
        decision.allowed = false;
        decision.reason_code = Some("managed_egress_unavailable".into());
        decision.message = Some("no managed backend is enabled".into());
    }
    decision
}

/// Check the pinned projection before allocating a run, without resolving
/// action inputs, secret values or invocation paths.
pub(super) fn check_birth(
    services: &super::RuntimeServices,
    workflow_ref: &str,
    run_id: &str,
    recipe: &Recipe,
) -> Result<()> {
    let invokes = managed_invokes(recipe);
    for (path, step) in &invokes {
        let StepExecutionDescriptor::Invoke {
            adapter,
            plugin_id,
            plugin,
            plugin_version,
            action,
            ..
        } = &step.execution
        else {
            bail!("managed_egress_invalid: {path} is not an invoke");
        };
        let requests = super::persisted_capabilities_for_step(recipe, path, None)
            .with_context(|| format!("capability_not_granted: {path}"))?;
        let resources = |kind| {
            requests
                .iter()
                .filter(move |r| r.capability == kind)
                .map(|r| r.resource.as_str())
        };
        let provider = resources(CapabilityName::Provider)
            .next()
            .with_context(|| format!("capability_not_granted: {path} has no provider"))?;
        let descriptor = KernelValue::from_json(serde_json::json!({
            "workflow_ref": workflow_ref,
            "adapter_kind": adapter,
            "plugin_id": plugin_id.as_ref().unwrap_or(plugin),
            "plugin_version": plugin_version,
            "action": action,
            "provider_kind": provider,
            "secret_refs": resources(CapabilityName::Secret).collect::<Vec<_>>(),
            "requested_capabilities": requests,
            "network_policy": step.effective_network_policy,
        }));
        let decision = services
            .policy
            .validate_step_execution(run_id, path, &descriptor)?;
        let decision = check_grants(step, &requests, decision);
        if !decision.allowed {
            bail!(
                "{}: step '{path}': {}",
                decision
                    .reason_code
                    .as_deref()
                    .unwrap_or("capability_not_granted"),
                decision
                    .message
                    .as_deref()
                    .unwrap_or("managed egress denied")
            );
        }
        if !supported(services, *adapter) {
            bail!("managed_egress_unavailable: step '{path}'");
        }
    }
    Ok(())
}
