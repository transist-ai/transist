// SPDX-License-Identifier: MPL-2.0
//! Local approver administration facade.
use std::path::{Path, PathBuf};
use transist_storage_local::approver_registry::{
    ApproverUpdate as Operation, LockedApproverRegistry, read_approver_key,
};

pub use transist_core::gate_authorization::ApproverGrant;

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
