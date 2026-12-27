// SPDX-License-Identifier: MPL-2.0
//! Network authority that must be fixed before binding any child inputs.

use anyhow::{Result, bail};
use transist_protocol::{
    AdapterKind, NetworkAccessMode, NetworkPolicy, NetworkPolicySource, Recipe, RecipeStep,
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
