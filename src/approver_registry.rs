// SPDX-License-Identifier: MPL-2.0
//! Local approver administration facade.
use std::path::{Path, PathBuf};
use transist_storage_local::approver_registry::{
    ApproverUpdate as Operation, LockedApproverRegistry, read_approver_key,
};

pub use transist_core::gate_authorization::ApproverGrant;

/// Applies the selected outcomes to one gate or all sign-offs in the installed recipe tree.
pub fn update_grants(
    home: &Path,
    id: &str,
    workflow: &str,
    gate: Option<&str>,
    decisions: &[crate::GateOutcome],
    revoke: bool,
) -> anyhow::Result<serde_json::Value> {
    use transist_protocol::{
        IdentifierKind, Recipe, StepExecutionDescriptor, runtime::GateKind, validate_identifier,
    };
    let (workflow_id, version) = workflow
        .split_once('@')
        .ok_or_else(|| anyhow::anyhow!("--workflow requires an exact id@version"))?;
    validate_identifier(IdentifierKind::WorkflowId, workflow_id)?;
    validate_identifier(IdentifierKind::WorkflowVersion, version)?;
    anyhow::ensure!(
        !decisions.is_empty()
            && decisions.iter().all(|d| matches!(
                d,
                crate::GateOutcome::Approved | crate::GateOutcome::Rejected
            )),
        "select approval or rejection"
    );
    fn visit(
        recipe: &Recipe,
        gates: &mut std::collections::BTreeSet<(String, String, String)>,
    ) -> anyhow::Result<()> {
        for step in &recipe.steps {
            if GateKind::from_execution(&step.execution) == Some(GateKind::Signoff) {
                let id = crate::application::runs::gates::gate_id_for_step(step)?;
                gates.insert((
                    recipe.workflow.id.clone(),
                    recipe.workflow.version.clone(),
                    id,
                ));
            }
            if let StepExecutionDescriptor::Subflow { recipe } = &step.execution {
                visit(recipe, gates)?;
            }
        }
        Ok(())
    }
    let mut gates = std::collections::BTreeSet::new();
    if let Some(gate) = gate {
        validate_identifier(IdentifierKind::GateId, gate)?;
        gates.insert((workflow_id.into(), version.into(), gate.into()));
    } else {
        let (recipe, _) = crate::application::workflows::load_compiled_recipe(home, workflow)?;
        recipe.require_gate_contract().map_err(anyhow::Error::msg)?;
        visit(&recipe, &mut gates)?;
        anyhow::ensure!(
            !gates.is_empty(),
            "installed workflow '{workflow}' has no sign-offs"
        );
    }
    let grants = gates
        .into_iter()
        .flat_map(|(workflow_id, workflow_version, gate_id)| {
            decisions.iter().map(move |decision| ApproverGrant {
                workflow_id: workflow_id.clone(),
                workflow_version: workflow_version.clone(),
                gate_id: gate_id.clone(),
                decision: *decision,
            })
        })
        .collect();
    let changed = LockedApproverRegistry::open(home)?.update_grants(id, grants, revoke)?;
    Ok(
        serde_json::json!({"id":id,"operation":if revoke {"revoke"} else {"grant"},"changed_grants":changed}),
    )
}

/// A requested change to the local public approver registry.
#[allow(missing_docs)]
pub enum ApproverUpdate {
    Register { display: String, key: PathBuf },
    Grant(ApproverGrant),
    Revoke(ApproverGrant),
    Disable,
    Remove,
    ReplaceKey(PathBuf),
}

/// Returns public registry rows for display.
pub fn list(home: &Path) -> anyhow::Result<serde_json::Value> {
    let registry = LockedApproverRegistry::open(home)?;
    Ok(serde_json::to_value(registry.list().collect::<Vec<_>>())?)
}

/// Returns one public registry row for display.
pub fn show(home: &Path, id: &str) -> anyhow::Result<serde_json::Value> {
    let registry = LockedApproverRegistry::open(home)?;
    let entry = registry
        .show(id)
        .ok_or_else(|| anyhow::anyhow!("approver not found"))?;
    Ok(serde_json::to_value(entry)?)
}

/// Applies a single authorized local administration operation.
pub fn update(home: &Path, id: &str, update: ApproverUpdate) -> anyhow::Result<serde_json::Value> {
    let operation = match update {
        ApproverUpdate::Register { display, key } => Operation::Register {
            display,
            key: read_approver_key(&key)?,
        },
        ApproverUpdate::Grant(grant) => Operation::Grant(grant),
        ApproverUpdate::Revoke(grant) => Operation::Revoke(grant),
        ApproverUpdate::Disable => Operation::Disable,
        ApproverUpdate::Remove => Operation::Remove,
        ApproverUpdate::ReplaceKey(key) => Operation::ReplaceKey(read_approver_key(&key)?),
    };
    let entry = LockedApproverRegistry::open(home)?.update(id, operation)?;
    Ok(serde_json::to_value(entry)?)
}
