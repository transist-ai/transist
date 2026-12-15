// SPDX-License-Identifier: MPL-2.0
//! Local public credentials and exact grants for gate decisions only.

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};
use transist_core::{
    TrustRootRecord,
    gate_authorization::{decode_gate_public_key, parse_gate_public_key},
};
use transist_protocol::gate_authorization::{GateAuthorizationRequest, GateDecisionPayload};
use transist_protocol::{IdentifierKind, validate_identifier};

use crate::{AnchoredDir, DirectoryLock, create_dir_all_durable, lock_directory};

const SCHEMA: &str = "transist.approver_registry.v1";
const FILE: &str = "approvers.json";
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

pub use transist_core::gate_authorization::ApproverGrant;

/// Registered identity. Removal leaves its ID and all key fingerprints reserved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approver {
    /// Stable local identity.
    pub id: String,
    /// Operator-defined display name.
    pub display: String,
    /// Current public key, absent after removal.
    pub key: Option<TrustRootRecord>,
    /// Whether this identity is disabled, including after removal.
    pub disabled: bool,
    /// Exact current grants.
    pub grants: Vec<ApproverGrant>,
    /// Fingerprints reserved by rotation or removal.
    pub retired_keys: Vec<String>,
}

/// One local registry mutation. All variants use the acceptance lock.
pub enum ApproverUpdate {
    /// Create an identity with no grants.
    Register {
        /// Display label for the new identity.
        display: String,
        /// Public verification credential.
        key: TrustRootRecord,
    },
    /// Add one exact grant.
    Grant(ApproverGrant),
    /// Delete one exact grant.
    Revoke(ApproverGrant),
    /// Disable without removing grants or the public key.
    Disable,
    /// Retire the identity and key and remove all grants.
    Remove,
    /// Rotate the key without changing the grants or disabled status.
    ReplaceKey(TrustRootRecord),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    schema: String,
    approvers: Vec<Approver>,
}

/// Reads a bounded admin public-key file. Never includes file contents in errors.
pub fn read_approver_key(path: &Path) -> Result<TrustRootRecord> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file = path
        .file_name()
        .ok_or_else(|| anyhow!("invalid_gate_public_key_file"))?;
    let raw = AnchoredDir::open(&parent.canonicalize()?)?.read_regular_bounded(
        Path::new(file),
        16 * 1024,
        false,
    )?;
    parse_gate_public_key(&raw).map(|(record, _)| record)
}

/// A checked registry snapshot held under the local registry lock.
pub struct LockedApproverRegistry {
    _lock: DirectoryLock,
    path: PathBuf,
    registry: Registry,
}

impl LockedApproverRegistry {
    /// Applies a set of exact grants under one lock and one atomic registry write.
    pub fn update_grants(
        mut self,
        id: &str,
        grants: Vec<ApproverGrant>,
        revoke: bool,
    ) -> Result<Vec<ApproverGrant>> {
        let entry = self
            .registry
            .approvers
            .iter_mut()
            .find(|entry| entry.id == id && entry.key.is_some())
            .context("approver not found")?;
        let mut changed = Vec::new();
        for grant in grants {
            if let Some(index) = entry.grants.iter().position(|g| g == &grant) {
                if revoke {
                    changed.push(entry.grants.remove(index));
                }
            } else if !revoke {
                entry.grants.push(grant.clone());
                changed.push(grant);
            }
        }
        if !changed.is_empty() {
            validate_registry(&self.registry)?;
            let raw = serde_json::to_vec_pretty(&self.registry)?;
            ensure!(raw.len() <= MAX_FILE_BYTES, "approver_registry_too_large");
            crate::atomic_io::write_replace_file(&self.path, &raw)?;
        }
        Ok(changed)
    }
    /// Locks and reads the registry. Acceptance must hold the root lease first.
    /// A missing file has no approvers; malformed or inaccessible data is an error.
    pub fn open(home: &Path) -> Result<Self> {
        let directory = home.join("policy");
        create_dir_all_durable(&directory)?;
        let lock = lock_directory(&directory)?;
        let registry = match AnchoredDir::open(&directory)?.read_regular_bounded(
            Path::new(FILE),
            MAX_FILE_BYTES as u64,
            true,
        ) {
            Ok(raw) => {
                serde_json::from_slice(&raw).map_err(|_| anyhow!("invalid_approver_registry"))?
            }
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|err| err.kind() == io::ErrorKind::NotFound) =>
            {
                Registry {
                    schema: SCHEMA.into(),
                    approvers: Vec::new(),
                }
            }
            Err(error) => return Err(error),
        };
        validate_registry(&registry).map_err(|_| anyhow!("invalid_approver_registry"))?;
        Ok(Self {
            _lock: lock,
            path: directory.join(FILE),
            registry,
        })
    }

    /// Lists active and disabled identities; removed identities remain internal tombstones.
    pub fn list(&self) -> impl Iterator<Item = &Approver> {
        self.registry
            .approvers
            .iter()
            .filter(|entry| entry.key.is_some())
    }

    /// Looks up a non-removed identity, including disabled ones.
    pub fn show(&self, id: &str) -> Option<&Approver> {
        self.list().find(|entry| entry.id == id)
    }

    /// Returns the active identity and current exact grant for a request and claimed decision.
    /// This does not verify the decision signature or the activation context.
    pub fn matching_grant(
        &self,
        request: &GateAuthorizationRequest,
        payload: &GateDecisionPayload,
    ) -> Option<(&Approver, &ApproverGrant)> {
        let entry = self.list().find(|entry| {
            !entry.disabled
                && entry
                    .key
                    .as_ref()
                    .is_some_and(|key| key.key_id == payload.key_id)
        })?;
        let grant = entry.grants.iter().find(|grant| {
            grant.workflow_id == request.workflow_id
                && grant.workflow_version == request.workflow_version
                && grant.gate_id == request.gate_id
                && grant.decision == payload.decision
        })?;
        Some((entry, grant))
    }

    /// Applies and atomically stores one mutation. Consumes the locked snapshot on error.
    pub fn update(mut self, id: &str, update: ApproverUpdate) -> Result<Approver> {
        let entries = &mut self.registry.approvers;
        let changed = if let ApproverUpdate::Register { display, key } = update {
            ensure!(
                !entries.iter().any(|entry| entry.id == id),
                "approver id already used"
            );
            entries.push(Approver {
                id: id.into(),
                display,
                key: Some(key),
                disabled: false,
                grants: Vec::new(),
                retired_keys: Vec::new(),
            });
            entries.last().expect("just inserted")
        } else {
            let entry = entries
                .iter_mut()
                .find(|entry| entry.id == id && entry.key.is_some())
                .ok_or_else(|| anyhow!("approver not found"))?;
            match update {
                ApproverUpdate::Grant(grant) => {
                    ensure!(
                        !entry.grants.contains(&grant),
                        "approver grant already exists"
                    );
                    entry.grants.push(grant);
                }
                ApproverUpdate::Revoke(grant) => {
                    let index = entry
                        .grants
                        .iter()
                        .position(|existing| existing == &grant)
                        .ok_or_else(|| anyhow!("approver grant not found"))?;
                    entry.grants.remove(index);
                }
                ApproverUpdate::Disable => entry.disabled = true,
                ApproverUpdate::Remove => {
                    entry
                        .retired_keys
                        .push(entry.key.take().expect("registered key").key_id);
                    entry.disabled = true;
                    entry.grants.clear();
                }
                ApproverUpdate::ReplaceKey(key) => {
                    entry
                        .retired_keys
                        .push(entry.key.replace(key).expect("registered key").key_id);
                }
                ApproverUpdate::Register { .. } => unreachable!("handled above"),
            }
            entry
        }
        .clone();
        validate_registry(&self.registry)?;
        let raw = serde_json::to_vec_pretty(&self.registry)?;
        ensure!(raw.len() <= MAX_FILE_BYTES, "approver_registry_too_large");
        crate::atomic_io::write_replace_file(&self.path, &raw)?;
        Ok(changed)
    }
}

fn validate_registry(registry: &Registry) -> Result<()> {
    ensure!(
        registry.schema == SCHEMA,
        "unsupported approver registry schema"
    );
    let mut ids = HashSet::new();
    let mut keys = HashSet::new();
    for entry in &registry.approvers {
        ensure!(
            validate_identifier(IdentifierKind::RunRef, &entry.id).is_ok(),
            "invalid approver id"
        );
        ensure!(ids.insert(&entry.id), "duplicate approver id");
        ensure!(
            !entry.display.trim().is_empty() && !entry.display.chars().any(char::is_control),
            "invalid approver display"
        );
        if let Some(key) = &entry.key {
            decode_gate_public_key(key)?;
            ensure!(keys.insert(&key.key_id), "approver key already used");
        } else {
            ensure!(
                entry.disabled && entry.grants.is_empty() && !entry.retired_keys.is_empty(),
                "invalid removed approver"
            );
        }
        for key in &entry.retired_keys {
            ensure!(
                key.len() == 64
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
                "invalid retired key id"
            );
            ensure!(keys.insert(key), "approver key already used");
        }
        let mut grants = HashSet::new();
        for grant in &entry.grants {
            validate_identifier(IdentifierKind::WorkflowId, &grant.workflow_id)?;
            validate_identifier(IdentifierKind::WorkflowVersion, &grant.workflow_version)?;
            validate_identifier(IdentifierKind::GateId, &grant.gate_id)?;
            ensure!(grants.insert(grant), "duplicate approver grant");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use transist_protocol::gate_authorization::GateOutcome;

    fn key() -> TrustRootRecord {
        parse_gate_public_key(include_bytes!(
            "../../../tests/fixtures/admin_tooling/test-org.pub"
        ))
        .unwrap()
        .0
    }

    fn second_key() -> TrustRootRecord {
        parse_gate_public_key(br#"{"schema":"transist.trust_root.v1","name":"second","key_id":"1eea7b5feb09e066233bbe74d9b74740aeef38762312232c50da17ac79fe377c","public_key":"vYu7EsGv/BfEbXPLAM++lb4b5H4RWZltHRir2j7yte4="}"#).unwrap().0
    }

    fn register(key: TrustRootRecord) -> ApproverUpdate {
        ApproverUpdate::Register {
            display: "Reviewer".into(),
            key,
        }
    }

    #[test]
    fn approver_registry_exact_grant_and_key_lifecycle() {
        let home = tempfile::tempdir().unwrap();
        let open = || LockedApproverRegistry::open(home.path()).unwrap();
        let mut request = transist_core::gate_authorization::parse_gate_authorization_request(
            include_bytes!("../../../tests/fixtures/gate_authorization/request.json"),
        )
        .unwrap();
        let mut payload = transist_core::gate_authorization::parse_signed_gate_decision(
            include_bytes!("../../../tests/fixtures/gate_authorization/decision.json"),
        )
        .unwrap()
        .payload()
        .clone();
        let grant = ApproverGrant {
            workflow_id: request.workflow_id.clone(),
            workflow_version: request.workflow_version.clone(),
            gate_id: request.gate_id.clone(),
            decision: payload.decision,
        };
        open().update("alice", register(second_key())).unwrap();
        open()
            .update("alice", ApproverUpdate::Grant(grant.clone()))
            .unwrap();
        assert!(open().matching_grant(&request, &payload).is_some());
        request.workflow_version = "0.1.1".into();
        assert!(open().matching_grant(&request, &payload).is_none());
        request.workflow_version = grant.workflow_version.clone();
        request.gate_id = "other".into();
        assert!(open().matching_grant(&request, &payload).is_none());
        request.gate_id = grant.gate_id.clone();
        payload.decision = GateOutcome::Rejected;
        assert!(open().matching_grant(&request, &payload).is_none());
        payload.decision = grant.decision;
        assert!(open().update("bob", register(second_key())).is_err());
        open()
            .update("alice", ApproverUpdate::ReplaceKey(key()))
            .unwrap();
        assert!(open().matching_grant(&request, &payload).is_none());
        assert!(open().update("bob", register(second_key())).is_err());
        payload.key_id = key().key_id;
        assert!(open().matching_grant(&request, &payload).is_some());
        open().update("alice", ApproverUpdate::Disable).unwrap();
        assert!(open().matching_grant(&request, &payload).is_none());
        open().update("alice", ApproverUpdate::Remove).unwrap();
        assert!(open().show("alice").is_none());
        assert!(open().update("alice", register(key())).is_err());
        assert!(open().update("bob", register(key())).is_err());
    }

    #[test]
    fn bulk_grant_fault_leaves_the_old_or_complete_registry() {
        use crate::fault_injection::{self, FAULT_AFTER_FILE_SYNC, FAULT_AFTER_RENAME};
        for fault in [FAULT_AFTER_FILE_SYNC, FAULT_AFTER_RENAME] {
            let home = tempfile::tempdir().unwrap();
            let open = || LockedApproverRegistry::open(home.path()).unwrap();
            open().update("alice", register(key())).unwrap();
            let grants = [GateOutcome::Approved, GateOutcome::Rejected]
                .map(|decision| ApproverGrant {
                    workflow_id: "release".into(),
                    workflow_version: "0.1.0".into(),
                    gate_id: "review".into(),
                    decision,
                })
                .to_vec();
            let locked = open();
            fault_injection::set(fault);
            let result = locked.update_grants("alice", grants.clone(), false);
            fault_injection::clear();
            assert!(result.is_err());
            let reloaded = open();
            let stored = &reloaded.show("alice").unwrap().grants;
            if fault == FAULT_AFTER_RENAME {
                assert_eq!(stored, &grants);
            } else {
                assert!(stored.is_empty());
            }
        }
    }

    #[test]
    fn approver_registry_serializes_concurrent_updates_and_denies_invalid_store() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for (id, key) in [("alice", key()), ("bob", second_key())] {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    LockedApproverRegistry::open(path)
                        .unwrap()
                        .update(id, register(key))
                        .unwrap();
                });
            }
        });
        assert_eq!(
            LockedApproverRegistry::open(path).unwrap().list().count(),
            2
        );
        std::fs::write(
            path.join("policy/approvers.json"),
            br#"{"schema":"unknown","approvers":[]}"#,
        )
        .unwrap();
        assert!(LockedApproverRegistry::open(path).is_err());
    }
}
