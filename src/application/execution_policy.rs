// SPDX-License-Identifier: MPL-2.0
//! Typed, allowlisted projections for execution-policy inspection.
//!
//! These are data transfer objects, not authorization decisions. Collectors must
//! project only the listed fields and sanitize untrusted identifiers and origins.

use serde::{Deserialize, Serialize};
use transist_protocol::{FilesystemPolicy, NetworkPolicy, WorkspaceAccessMode};

pub(crate) mod projection;

/// Wire schema for execution-policy reports.
pub const EXECUTION_POLICY_SCHEMA: &str = "transist.execution_policy.v1";

/// An execution-policy report. The view determines which evidence is present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionPolicyReport {
    /// Schema identifier.
    pub schema: String,
    /// Prospective or historical report.
    #[serde(flatten)]
    pub view: ExecutionPolicyView,
}

/// The two independent inspection views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum ExecutionPolicyView {
    /// Static validation of an installed workflow.
    Prospective {
        /// Installed workflow reference.
        workflow_ref: String,
        /// Path representation.
        path_mode: PathMode,
        /// Validation is static and creates no run.
        evaluation_mode: EvaluationMode,
        /// Always false for static validation.
        run_created: bool,
        /// Aggregate validation outcome.
        validation_status: super::workflows::ValidationStatus,
        /// Overall report status code.
        status: String,
        /// Runtime context.
        context: Box<PolicyContext>,
        /// Sanitized checks, including successful checks.
        checks: Vec<PolicyCheck>,
        /// Reachable invoke steps.
        steps: Vec<ProspectiveStep>,
    },
    /// Evidence saved for a selected run and its descendants.
    Historical {
        /// Selected run.
        run_id: String,
        /// Path representation.
        path_mode: PathMode,
        /// Evidence completeness.
        completeness: Completeness,
        /// Missing or invalid evidence.
        gaps: Vec<PolicyGap>,
        /// Selected run followed by descendants.
        runs: Vec<HistoricalRun>,
    },
}

/// Representation of paths in a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathMode {
    /// Exact local paths.
    Exact,
    /// Stable report-local path aliases.
    Masked,
}

/// How a prospective report was evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationMode {
    /// Static validation, not live readiness.
    Validation,
}

/// Completeness of historical evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completeness {
    /// All required evidence was available.
    Complete,
    /// Some required evidence was unavailable or invalid.
    Partial,
}

/// Only posture fields relevant to policy inspection; null means unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyContext {
    /// Runtime operating mode.
    pub runtime_mode: Option<String>,
    /// Policy profile.
    pub policy_profile: Option<String>,
    /// Capability enforcement mode.
    pub capability_enforcement: Option<String>,
    /// Trusted execution mode.
    pub trusted_execution_mode: Option<String>,
    /// Trust decision code.
    pub trust_decision: Option<String>,
    /// Local-only mode, if known.
    pub local_only_mode: Option<bool>,
    /// Transfer recording setting.
    pub transfer_recording: Option<String>,
    /// Saved recording mode.
    pub recording_mode: Option<String>,
}

/// A check without its potentially sensitive message or remediation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyCheck {
    /// Affected step, if applicable.
    pub step_path: Option<String>,
    /// Stable check code.
    pub code: String,
    /// Check outcome.
    pub status: super::workflows::ValidationStatus,
}

/// A gap in historical evidence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PolicyGap {
    /// Affected run.
    pub run_id: String,
    /// Affected step, if known.
    pub step_id: Option<String>,
    /// Execution ordinal, if known.
    pub execution: Option<u32>,
    /// Evidence source code.
    pub source: String,
    /// Stable reason code.
    pub code: String,
}

/// A historical run and its invoke steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoricalRun {
    /// Run identity.
    pub run_id: String,
    /// Parent run identity, if any.
    pub parent_run_id: Option<String>,
    /// Workflow identity, if established.
    pub workflow_ref: Option<String>,
    /// Saved context only.
    pub context: PolicyContext,
    /// Invoke steps, including unstarted steps.
    pub steps: Vec<HistoricalStep>,
}

/// Execution phase, ordered as displayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    /// Main workflow.
    Main,
    /// Cleanup workflow.
    Cleanup,
}

/// Shared identity and policy declarations for an invoke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyStep {
    /// Root-relative step path.
    pub step_path: String,
    /// Execution phase.
    pub phase: StepPhase,
    /// Adapter identifier.
    pub adapter: Option<String>,
    /// Plugin identifier.
    pub plugin_id: Option<String>,
    /// Plugin version.
    pub plugin_version: Option<String>,
    /// Action identifier.
    pub action: Option<String>,
    /// Bound declarations.
    pub requested: RequestedPolicy,
    /// Resolved recipe policy, before dispatch narrowing.
    pub resolved: PolicyPair,
}

/// Prospective invoke projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProspectiveStep {
    /// Common invoke fields.
    #[serde(flatten)]
    pub step: PolicyStep,
    /// Current static evaluation.
    pub current: PolicyEvaluation,
}

/// Historical invoke projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoricalStep {
    /// Common invoke fields.
    #[serde(flatten)]
    pub step: PolicyStep,
    /// Immutable recorded attempts.
    pub attempts: Vec<PolicyAttempt>,
}

/// Bound workflow, step and workspace declarations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedPolicy {
    /// Workflow-level overrides.
    pub workflow: PolicyOverrides,
    /// Step-level overrides.
    pub step: PolicyOverrides,
    /// Workspace declaration.
    pub workspace: Option<WorkspaceDeclaration>,
}

/// Declared overrides; absent overrides are omitted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyOverrides {
    /// Declared network policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkProjection>,
    /// Declared filesystem policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<FilesystemProjection>,
}

/// Bound workspace declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDeclaration {
    /// Workspace path.
    pub path: Option<String>,
    /// Explicit or default access.
    pub access: Option<WorkspaceAccessMode>,
}

/// Network and filesystem policies with their resolution sources.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyPair {
    /// Network policy, or null when unknown.
    pub network: Option<SourcedNetwork>,
    /// Filesystem policy, or null when unknown.
    pub filesystem: Option<SourcedFilesystem>,
}

/// Network policy and its source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcedNetwork {
    /// Source code, if known.
    pub source: Option<String>,
    /// Projected policy fields.
    #[serde(flatten)]
    pub policy: NetworkProjection,
}

/// Filesystem policy and its source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcedFilesystem {
    /// Source code, if known.
    pub source: Option<String>,
    /// Projected policy fields.
    #[serde(flatten)]
    pub policy: FilesystemProjection,
}

/// Allowlisted protocol network fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkProjection {
    /// Network mode.
    pub mode: transist_protocol::NetworkAccessMode,
    /// Host names; unsafe values are null, not silently discarded.
    pub allow_hosts: Vec<Option<String>>,
    /// Allowed ports.
    pub allow_ports: Vec<u16>,
    /// TLS requirement.
    pub tls_required: bool,
    /// Redirect limit.
    pub max_redirects: u32,
}

impl NetworkProjection {
    /// Project a protocol policy, replacing unsafe hosts with null.
    pub fn from_policy(policy: &NetworkPolicy) -> Self {
        Self {
            mode: policy.mode,
            allow_hosts: policy
                .allow_hosts
                .iter()
                .map(|host| safe_host(host).or_else(|| safe_origin(host)))
                .collect(),
            allow_ports: policy.allow_ports.clone(),
            tls_required: policy.tls_required,
            max_redirects: policy.max_redirects,
        }
    }
}

/// Allowlisted protocol filesystem fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesystemProjection {
    /// Workspace access, or null if undeclared or unknown.
    pub workspace_access: Option<WorkspaceAccessMode>,
    /// External read paths.
    pub read_allow_paths: Vec<String>,
    /// External write paths.
    pub write_allow_paths: Vec<String>,
    /// Request workspace root, when available.
    pub workspace_root: Option<String>,
}

impl FilesystemProjection {
    /// Project a protocol policy and an optional request workspace root.
    pub fn from_policy(policy: &FilesystemPolicy, workspace_root: Option<String>) -> Self {
        Self {
            workspace_access: policy.workspace_access.as_ref().map(|access| access.mode),
            read_allow_paths: policy.read_allow_paths.clone(),
            write_allow_paths: policy.write_allow_paths.clone(),
            workspace_root,
        }
    }
}

/// Current static or recorded attempt policy evaluation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyEvaluation {
    /// Provider kind, if known.
    pub provider_kind: Option<String>,
    /// Actual static or recorded request policy.
    pub effective: PolicyPair,
    /// Observed narrowing or merging codes.
    pub changes: Vec<String>,
    /// Filesystem and network capability coverage.
    pub grants: Vec<PolicyGrant>,
    /// Host support, if evaluated.
    pub support: Option<PolicySupport>,
    /// Stable denial code, never free text.
    pub denial_reason: Option<String>,
}

/// A historical execution attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyAttempt {
    /// Recorded execution ordinal.
    pub execution: u32,
    /// Recorded status.
    pub status: String,
    /// Saved request projection.
    #[serde(flatten)]
    pub evaluation: PolicyEvaluation,
    /// Verified managed broker evidence, if available.
    pub managed_egress: Option<ManagedEgressProjection>,
}

/// Managed broker evidence without raw receipts or errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedEgressProjection {
    /// Backend code.
    pub backend: Option<String>,
    /// Verified per-pair connection counts, or null if incomplete.
    pub connected_by_pair: Option<Vec<ManagedPair>>,
    /// Verified denial counts by stable code, or null if incomplete.
    pub denials: Option<Vec<ManagedCount>>,
    /// Verified diagnostic counts by stable code, or null if unavailable.
    pub diagnostics: Option<Vec<ManagedCount>>,
}

/// Verified connection count for a host and port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedPair {
    /// Safe host.
    pub host: String,
    /// Port.
    pub port: u16,
    /// Connection count.
    pub connections: u64,
}

/// Count associated with a stable diagnostic code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedCount {
    /// Stable code.
    pub code: String,
    /// Verified count.
    pub count: u64,
}

/// One requested capability and its coverage, not an authorization decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyGrant {
    /// Filesystem or network capability code.
    pub capability: String,
    /// Exact resource in local reports.
    pub resource: Option<String>,
    /// Requested operations.
    pub operations: Vec<String>,
    /// Coverage outcome.
    pub coverage: GrantCoverage,
}

/// Capability coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantCoverage {
    /// Covered by a grant.
    Granted,
    /// Explicitly evaluated and not covered.
    Missing,
    /// Enforcement was bypassed, not granted.
    Bypassed,
    /// Coverage cannot be established.
    Unknown,
}

/// Static platform support, not proof of live readiness.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicySupport {
    /// Operating system code.
    pub os: Option<String>,
    /// Architecture code.
    pub arch: Option<String>,
    /// Filesystem boundary result code.
    pub filesystem_workspace_boundary: Option<String>,
    /// Network boundary result code.
    pub network_egress_boundary: Option<String>,
    /// Managed egress availability.
    pub managed_egress_available: Option<bool>,
    /// Stable limitation codes.
    pub limits: Vec<String>,
}

impl ExecutionPolicyReport {
    /// Returns whether required static validation passed, without implying live readiness.
    pub fn is_validation_passed(&self) -> bool {
        matches!(
            self.view,
            ExecutionPolicyView::Prospective {
                validation_status: super::workflows::ValidationStatus::Passed,
                ..
            }
        )
    }

    /// Construct a report with the current schema identifier.
    pub fn new(view: ExecutionPolicyView) -> Self {
        Self {
            schema: EXECUTION_POLICY_SCHEMA.to_owned(),
            view,
        }
    }

    /// Sort report rows deterministically without changing the selected run.
    pub fn sort(&mut self) {
        match &mut self.view {
            ExecutionPolicyView::Prospective { steps, .. } => {
                steps.sort_by(|a, b| {
                    (&a.step.phase, &a.step.step_path).cmp(&(&b.step.phase, &b.step.step_path))
                });
                for step in steps {
                    sort_grants(&mut step.current.grants);
                }
            }
            ExecutionPolicyView::Historical { gaps, runs, .. } => {
                gaps.sort();
                gaps.dedup();
                if runs.len() > 1 {
                    runs[1..].sort_by(|a, b| a.run_id.cmp(&b.run_id));
                }
                for run in runs {
                    run.steps.sort_by(|a, b| {
                        (&a.step.phase, &a.step.step_path).cmp(&(&b.step.phase, &b.step.step_path))
                    });
                    for step in &mut run.steps {
                        step.attempts.sort_by_key(|attempt| attempt.execution);
                        for attempt in &mut step.attempts {
                            sort_grants(&mut attempt.evaluation.grants);
                        }
                    }
                }
            }
        }
    }
}

fn sort_grants(grants: &mut [PolicyGrant]) {
    for grant in grants.iter_mut() {
        grant.operations.sort();
        grant.operations.dedup();
    }
    grants.sort_by(|a, b| {
        (&a.capability, &a.resource, &a.operations).cmp(&(
            &b.capability,
            &b.resource,
            &b.operations,
        ))
    });
}

/// Return an ASCII identifier or code only when it contains no free text or path.
pub fn safe_identifier(value: &str) -> Option<String> {
    if value.is_empty()
        || value.len() > 256
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'@' | b':'))
    {
        return None;
    }
    Some(value.to_owned())
}

/// Return a host only if it is a bare DNS name or IP address.
pub fn safe_host(value: &str) -> Option<String> {
    if value.parse::<std::net::IpAddr>().is_ok() {
        return Some(value.to_owned());
    }
    if value.is_empty()
        || value.len() > 253
        || !value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return None;
    }
    Some(value.to_owned())
}

/// Return a canonical HTTP(S) origin only; reject credentials, paths and fragments.
pub fn safe_origin(value: &str) -> Option<String> {
    let (_, authority) = value.split_once("://")?;
    if authority
        .strip_suffix('/')
        .unwrap_or(authority)
        .contains(['/', '\\', '@'])
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let url = reqwest::Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return None;
    }
    let host = url.host_str()?;
    safe_host(host.trim_start_matches('[').trim_end_matches(']'))?;
    Some(format!(
        "{}://{host}:{}",
        url.scheme(),
        url.port_or_known_default()?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ValidationStatus;

    fn step(path: &str, phase: StepPhase) -> PolicyStep {
        PolicyStep {
            step_path: path.into(),
            phase,
            adapter: None,
            plugin_id: None,
            plugin_version: None,
            action: None,
            requested: RequestedPolicy::default(),
            resolved: PolicyPair::default(),
        }
    }

    #[test]
    fn execution_policy_contract_prospective_round_trip_and_safe_fields() {
        let network = NetworkProjection::from_policy(&NetworkPolicy {
            allow_hosts: vec![
                "example.org".into(),
                "secret:password@example.org".into(),
                "https://example.org:443".into(),
            ],
            ..NetworkPolicy::default()
        });
        let mut report = ExecutionPolicyReport::new(ExecutionPolicyView::Prospective {
            workflow_ref: "example@v1".into(),
            path_mode: PathMode::Exact,
            evaluation_mode: EvaluationMode::Validation,
            run_created: false,
            validation_status: ValidationStatus::Passed,
            status: "passed".into(),
            context: Box::new(PolicyContext {
                local_only_mode: Some(false),
                ..Default::default()
            }),
            checks: vec![],
            steps: vec![
                ProspectiveStep {
                    step: step("a", StepPhase::Cleanup),
                    current: PolicyEvaluation::default(),
                },
                ProspectiveStep {
                    step: step("z", StepPhase::Main),
                    current: PolicyEvaluation {
                        effective: PolicyPair {
                            network: Some(SourcedNetwork {
                                source: Some("builtin".into()),
                                policy: network,
                            }),
                            filesystem: None,
                        },
                        ..Default::default()
                    },
                },
            ],
        });
        report.sort();
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["schema"], EXECUTION_POLICY_SCHEMA);
        assert_eq!(value["view"], "prospective");
        assert_eq!(value["steps"][0]["step_path"], "z");
        assert_eq!(
            value["steps"][0]["current"]["effective"]["network"]["max_redirects"],
            0
        );
        assert_eq!(
            value["steps"][0]["current"]["effective"]["network"]["tls_required"],
            false
        );
        assert_eq!(
            value["steps"][0]["current"]["effective"]["network"]["allow_ports"],
            serde_json::json!([])
        );
        assert!(value["steps"][0]["current"]["effective"]["network"]["allow_hosts"][1].is_null());
        assert_eq!(
            value["steps"][0]["current"]["effective"]["network"]["allow_hosts"][2],
            "https://example.org:443"
        );
        assert!(value["context"]["runtime_mode"].is_null());
        assert!(!value.to_string().contains("secret:password"));
        assert_eq!(
            serde_json::from_value::<ExecutionPolicyReport>(value).unwrap(),
            report
        );
    }

    #[test]
    fn execution_policy_contract_historical_order_and_round_trip() {
        let attempt = |execution| PolicyAttempt {
            execution,
            status: "failed".into(),
            evaluation: PolicyEvaluation::default(),
            managed_egress: None,
        };
        let mut report = ExecutionPolicyReport::new(ExecutionPolicyView::Historical {
            run_id: "selected".into(),
            path_mode: PathMode::Masked,
            completeness: Completeness::Partial,
            gaps: vec![],
            runs: vec![
                HistoricalRun {
                    run_id: "selected".into(),
                    parent_run_id: None,
                    workflow_ref: None,
                    context: PolicyContext::default(),
                    steps: vec![HistoricalStep {
                        step: step("invoke", StepPhase::Main),
                        attempts: vec![attempt(10), attempt(2)],
                    }],
                },
                HistoricalRun {
                    run_id: "z".into(),
                    parent_run_id: Some("selected".into()),
                    workflow_ref: None,
                    context: PolicyContext::default(),
                    steps: vec![],
                },
                HistoricalRun {
                    run_id: "a".into(),
                    parent_run_id: Some("selected".into()),
                    workflow_ref: None,
                    context: PolicyContext::default(),
                    steps: vec![],
                },
            ],
        });
        report.sort();
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["runs"][0]["run_id"], "selected");
        assert_eq!(value["runs"][1]["run_id"], "a");
        assert_eq!(value["runs"][0]["steps"][0]["attempts"][0]["execution"], 2);
        assert!(value["runs"][0]["steps"][0]["attempts"][0]["managed_egress"].is_null());
        assert_eq!(
            serde_json::from_value::<ExecutionPolicyReport>(value).unwrap(),
            report
        );
    }

    #[test]
    fn execution_policy_contract_sanitizers_reject_unsafe_values() {
        assert_eq!(
            safe_origin("https://example.com:443"),
            Some("https://example.com:443".into())
        );
        for value in [
            "https://user:secret@example.com",
            "https://example.com/private",
            "https://example.com/private/..",
            "https://example.com/?token=secret",
            "ftp://example.com",
            "https://example.com/#secret",
            "https://",
        ] {
            assert_eq!(safe_origin(value), None, "{value}");
        }
        assert_eq!(safe_host("example.com"), Some("example.com".into()));
        assert_eq!(safe_host("example.com/secret"), None);
        assert_eq!(
            safe_identifier("network_allowlist_unsupported"),
            Some("network_allowlist_unsupported".into())
        );
        assert_eq!(safe_identifier("failed with secret"), None);
        assert_eq!(safe_identifier("/internal/path"), None);
    }

    #[test]
    fn execution_policy_contract_grants_and_filesystem_projection() {
        let filesystem = FilesystemPolicy {
            workspace_access: Some(Default::default()),
            ..Default::default()
        };
        let projected = FilesystemProjection::from_policy(&filesystem, Some("/workspace".into()));
        assert_eq!(projected.workspace_access, Some(WorkspaceAccessMode::Full));
        assert!(projected.read_allow_paths.is_empty());
        let grant = |resource: &str, operations: Vec<&str>| PolicyGrant {
            capability: "filesystem".into(),
            resource: Some(resource.into()),
            operations: operations.into_iter().map(str::to_owned).collect(),
            coverage: GrantCoverage::Bypassed,
        };
        let mut grants = vec![
            grant("/z", vec!["write", "read", "read"]),
            grant("/a", vec![]),
        ];
        sort_grants(&mut grants);
        assert_eq!(grants[0].resource.as_deref(), Some("/a"));
        assert_eq!(grants[1].operations, ["read", "write"]);
        assert_eq!(
            serde_json::to_value(&grants[1]).unwrap()["coverage"],
            "bypassed"
        );
    }
}
