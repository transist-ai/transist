// SPDX-License-Identifier: MPL-2.0
//! Runtime recipe and persisted execution records shared across Transist layers.

mod skills;
pub use skills::*;
mod dataflow;
pub use dataflow::*;
mod documents;
pub use documents::*;
mod loop_routing;
pub use loop_routing::validate_recipe_loop_routing;

pub use crate::filesystem_policy::{
    FilesystemPolicy, FilesystemPolicySource, WorkspaceAccessMode, WorkspaceAccessPolicy,
};
pub use crate::network_policy::{NetworkAccessMode, NetworkPolicy, NetworkPolicySource};
use crate::prerequisites::PrerequisiteSet;
use crate::{CapabilityRequest, KernelValue};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, PathBuf};

/// Schema identifier for persisted run locators.
pub const RUN_LOCATOR_SCHEMA_V1: &str = "transist.run_locator.v1";
/// Schema identifier for persisted active invocation records.
pub const ACTIVE_INVOCATION_RECORD_SCHEMA_V1: &str = "transist.active_invocation.v1";

/// Stable workflow identity stored in recipes and persisted run metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowRef {
    /// Workflow id without version decoration.
    pub id: String,
    /// Workflow version string.
    pub version: String,
}

/// Durable mapping from a run id to its relative local run-root path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunLocator {
    /// Locator schema version.
    pub schema: String,
    /// Stable run id.
    pub run_id: String,
    /// Root run id for the lineage tree.
    pub root_run_id: String,
    /// Optional direct parent run id for an embedded child run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// Run-root path relative to `<home>/runs/`.
    pub relative_path: String,
}

impl RunLocator {
    /// Returns the validated relative path encoded by this locator.
    pub fn relative_path_buf(&self) -> std::io::Result<PathBuf> {
        let path = PathBuf::from(&self.relative_path);
        if path.as_os_str().is_empty() || path.is_absolute() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("run locator path is not relative: {}", self.relative_path),
            ));
        }
        if path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "run locator path contains unsupported component: {}",
                    self.relative_path
                ),
            ));
        }
        Ok(path)
    }
}

/// Durable record describing an in-flight adapter invocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveInvocationRecord {
    /// Schema identifier.
    pub schema: String,
    /// Stable invocation id.
    pub invoke_id: String,
    /// Owning run id.
    pub run_id: String,
    /// Owning step id.
    pub step_id: String,
    /// Adapter kind that owns the process.
    pub adapter_kind: String,
    /// Root process id.
    pub pid: u32,
    /// Optional process-group id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    /// Executor process id.
    pub executor_pid: u32,
    /// Spawn timestamp in Unix milliseconds.
    pub started_at_ms: u64,
    /// OS process-birth token used for PID reuse protection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_birth_token: Option<String>,
}

/// Recipe repository descriptor retained for authored source provenance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecipeRepository {
    /// Repository identifier.
    pub id: String,
    /// Repository path or URL as authored.
    pub path: String,
    /// Whether this repository is treated as the default source root.
    #[serde(default)]
    pub default: bool,
}

/// Declared execution workspace for a workflow or persisted run.
///
/// The authored `path` may be an absolute literal or an exact immutable input
/// reference. Fresh run creation resolves it to a canonical absolute path and
/// persists that result in the run-scoped recipe and state record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceBinding {
    /// Authored path template or resolved canonical absolute workspace path.
    pub path: String,
    /// Access requested for the workspace.
    pub access: WorkspaceAccessMode,
}

/// Persisted input schema for one compiled recipe input.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecipeInputSpec {
    /// Kernel value type name expected for the input.
    #[serde(rename = "type")]
    pub value_type: String,
    /// Whether the runtime requires the caller to provide a value.
    #[serde(default)]
    pub required: bool,
    /// Optional default value materialized when the caller omits the input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<KernelValue>,
    /// Human-oriented description preserved from authored workflow input docs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Compiled execution mode for a recipe step.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepExecutionDescriptor {
    /// Invoke a plugin action through a concrete adapter surface.
    Invoke {
        /// Adapter family that owns this invocation.
        adapter: crate::AdapterKind,
        /// Stable plugin package id retained explicitly in compiled recipe state.
        ///
        /// Older recipes may omit this additive field; in that case `plugin`
        /// remains the compatibility source of truth.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin_id: Option<String>,
        /// Plugin package id that owns the action.
        plugin: String,
        /// Plugin action id to invoke.
        action: String,
        /// Execution kind selected by compilation for the adapter call.
        execution_kind: String,
        /// Concrete plugin version pinned at compile time, when a
        /// `plugin_version` selector was present on the authored step or
        /// inferred from a single installed version.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin_version: Option<String>,
        /// Deterministic SHA-256 digest of the installed plugin directory
        /// pinned at compile time, so runtime re-entry can detect byte-level
        /// drift in the pinned plugin. Absent when no home context was
        /// available at compile time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin_sha256: Option<String>,
    },
    /// Execute a built-in control-flow primitive.
    Control {
        /// Primitive id, such as a gate or branch operation.
        primitive: String,
    },
    /// Execute a nested compiled recipe as a subflow.
    Subflow {
        /// Fully compiled child recipe for the subflow.
        recipe: Box<Recipe>,
    },
}

/// Compiled step record retained in a recipe.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecipeStep {
    /// Stable step id.
    pub id: String,
    /// Execution descriptor for the step.
    pub execution: StepExecutionDescriptor,
    /// Materialized static `with` bindings supplied to the step.
    #[serde(default)]
    pub with: BTreeMap<String, KernelValue>,
    /// Optional prompt binding for prompt-capable actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_binding: Option<RecipePromptBinding>,
    /// Optional rendered skills bundle for prompt-capable actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_binding: Option<RecipeSkillsBinding>,
    /// Variable assignments evaluated after the step completes successfully.
    ///
    /// Keys are workflow-var names; values are `KernelValue` literals or
    /// placeholder strings (`{{inputs.*}}`, `{{steps.<id>.out.*}}`) resolved
    /// at runtime against `workflow_inputs` and the step's own `last_result`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, KernelValue>,
    /// Optional authored filesystem policy override for this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem_policy: Option<FilesystemPolicy>,
    /// Optional authored network policy override for this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_policy: Option<NetworkPolicy>,
    /// Effective resolved filesystem policy for this step, populated at
    /// prepare time by merging global, workflow, and step policies. Persisted
    /// in `recipe.yaml` so resume and replay never re-read global settings.
    #[serde(default, skip_serializing_if = "FilesystemPolicy::is_default")]
    pub effective_filesystem_policy: FilesystemPolicy,
    /// Source of the effective filesystem policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_filesystem_policy_source: Option<FilesystemPolicySource>,
    /// Effective resolved network policy for this step, populated at prepare
    /// time by merging global, workflow, and step policies.
    #[serde(default, skip_serializing_if = "NetworkPolicy::is_default")]
    pub effective_network_policy: NetworkPolicy,
    /// Source of the effective network policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_network_policy_source: Option<NetworkPolicySource>,
}

/// Terminal outcome that activates a cleanup step.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum CleanupTrigger {
    /// Run completed successfully.
    Success,
    /// Run was canceled.
    Canceled,
    /// Run failed and requires explicit cleanup.
    Failed,
}

/// Compiled cleanup step retained separately from the main workflow graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecipeCleanupStep {
    /// Cleanup trigger outcomes that activate this step.
    #[serde(default)]
    pub when: Vec<CleanupTrigger>,
    /// Flattened invoke step contents reused by cleanup execution.
    #[serde(flatten)]
    pub step: RecipeStep,
}

/// Mapping from authored prompt data into runtime step inputs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecipePromptBinding {
    /// Input field that receives inline prompt text.
    pub inline_field: String,
    /// Optional input field that receives a prompt file path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_field: Option<String>,
    /// Authored prompt source retained by compilation.
    pub source: RecipePromptSource,
}

/// Authored prompt source preserved in the compiled recipe.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecipePromptSource {
    /// Inline prompt text embedded directly in the workflow.
    Inline {
        /// Prompt text copied directly into the compiled recipe.
        value: String,
    },
    /// Prompt text loaded from a file path during compilation.
    File {
        /// Source file path as recorded by compilation.
        path: String,
    },
}

/// Graph edge describing a possible transition between recipe steps.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecipeGraphEdge {
    /// Compiler-owned bounded-loop edge identity; absent for legacy routing.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "loop_routing::present_metadata"
    )]
    pub loop_route: Option<RecipeLoopRoute>,
    /// Source step id.
    pub from: String,
    /// Destination step id.
    pub to: String,
    /// Event name that triggers the transition.
    pub event: String,
    /// Optional guard expression that must evaluate truthy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<String>,
    /// Optional loop metadata retained for replay and inspection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#loop: Option<RecipeLoop>,
}

/// Loop metadata attached to a compiled graph edge.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecipeLoop {
    /// Optional loop condition that must remain true to continue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub while_expr: Option<String>,
    /// Optional completion condition that terminates the loop when true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_expr: Option<String>,
    /// Optional iteration cap for the edge-local loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iters: Option<u32>,
}

/// Compiled transition graph for a recipe.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecipeGraph {
    /// Explicit bounded-loop routing revision. Missing selects legacy semantics.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "loop_routing::present_metadata"
    )]
    pub loop_routing_version: Option<u32>,
    /// Entry step id.
    pub entry: String,
    /// Directed edges between steps.
    #[serde(default)]
    pub edges: Vec<RecipeGraphEdge>,
    /// Optional global graph iteration cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,
}

/// Compiler-owned identification of one loop wrapper's entry or normal exit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RecipeLoopRoute {
    /// Recipe-local loop wrapper step id.
    pub owner_step_id: String,
    /// Transition role relative to the wrapper's declared body topology.
    pub role: RecipeLoopRouteRole,
}

/// Role of a compiler-owned bounded-loop transition.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecipeLoopRouteRole {
    /// Enter the loop body.
    Enter,
    /// Leave the loop through its normal successor.
    Exit,
}

/// Gate behavior revision pinned at compilation and run birth.
pub const GATE_CONTRACT_VERSION: u32 = 1;

/// Rejects missing or unsupported gate revisions at execution boundaries.
pub fn require_gate_contract_version(version: u32) -> Result<(), String> {
    if version != GATE_CONTRACT_VERSION {
        return Err(format!(
            "unsupported gate contract version {version} (expected {GATE_CONTRACT_VERSION}); preserve the original binary and home, or install reviewed definitions and start a fresh run in a compatible new home"
        ));
    }
    Ok(())
}

/// The authored role of a gate, independent of policy and stored evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateKind {
    /// Direct implementation feedback.
    Feedback,
    /// Signed approval or rejection in a governed home.
    Signoff,
}

impl GateKind {
    /// Returns the authored and compiled wire name of the gate.
    pub const fn as_primitive(self) -> &'static str {
        match self {
            Self::Feedback => "control.gate.manual",
            Self::Signoff => "control.gate.signoff",
        }
    }

    /// Classifies a control primitive by its exact wire name.
    pub fn from_primitive(primitive: &str) -> Option<Self> {
        [Self::Feedback, Self::Signoff]
            .into_iter()
            .find(|kind| kind.as_primitive() == primitive)
    }

    /// Classifies only persisted control steps, never invoke or subflow steps.
    pub fn from_execution(execution: &StepExecutionDescriptor) -> Option<Self> {
        match execution {
            StepExecutionDescriptor::Control { primitive } => Self::from_primitive(primitive),
            _ => None,
        }
    }
}

/// Checks whether an exact control wire name is supported by this runtime.
pub fn is_supported_control_primitive(primitive: &str) -> bool {
    matches!(primitive, "control.noop" | "control.finish")
        || GateKind::from_primitive(primitive).is_some()
}

/// Diagnostic shared by authoring and preparation when the removed flag is present.
pub const LEGACY_GATE_FLAG_ERROR: &str = "with.verified_authorization was removed; use control.gate.manual for feedback or control.gate.signoff for signed approval";

/// Fully compiled workflow recipe consumed by the runtime kernel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Recipe {
    /// Zero represents a historical recipe without a gate contract revision.
    #[serde(default, skip_serializing_if = "is_zero_gate_contract_version")]
    pub gate_contract_version: u32,
    /// Root-lexical managed document declarations, distinct from action data and authority.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub documents: BTreeMap<String, DocumentDeclaration>,
    /// Recipe schema version string.
    pub schema: String,
    /// Source workflow identity.
    pub workflow: WorkflowRef,
    /// Optional source directory retained for provenance and local inspection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_dir: Option<String>,
    /// Optional authored workspace binding preserved in registry recipes and
    /// resolved to a canonical path in run-scoped recipes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceBinding>,
    /// Source repositories associated with the authored workflow.
    #[serde(default)]
    pub repositories: Vec<RecipeRepository>,
    /// Workflow-level host prerequisites enforced before step dispatch.
    #[serde(default, skip_serializing_if = "PrerequisiteSet::is_empty")]
    pub prerequisites: PrerequisiteSet,
    /// Optional authored workflow-level filesystem policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem_policy: Option<FilesystemPolicy>,
    /// Optional authored workflow-level network policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_policy: Option<NetworkPolicy>,
    /// Compiled input schema for caller-supplied run inputs.
    #[serde(default)]
    pub inputs: BTreeMap<String, RecipeInputSpec>,
    /// Ordered step records owned by the recipe.
    #[serde(default)]
    pub steps: Vec<RecipeStep>,
    /// Optional cleanup steps retained separately from the main workflow graph.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<RecipeCleanupStep>,
    /// Optional execution graph for non-linear control flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<RecipeGraph>,
    /// Complete normalized capability requests keyed by recipe step id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub capabilities: BTreeMap<String, Vec<CapabilityRequest>>,
    /// Whether the capability map was materialized by the kernel authority
    /// projection. Older and hand-built recipes remain readable, but a run
    /// born from a materialized recipe fails closed if its map is altered.
    #[serde(default)]
    pub capabilities_persisted: bool,
}

fn is_zero_gate_contract_version(version: &u32) -> bool {
    *version == 0
}

impl Recipe {
    /// Validates control primitives throughout the executable recipe tree.
    pub fn validate_control_primitives(&self) -> Result<(), String> {
        for step in self
            .steps
            .iter()
            .chain(self.cleanup.iter().map(|cleanup| &cleanup.step))
        {
            match &step.execution {
                StepExecutionDescriptor::Control { primitive }
                    if !is_supported_control_primitive(primitive) =>
                {
                    return Err(format!(
                        "recipe {}@{} step '{}': unsupported control primitive '{primitive}'",
                        self.workflow.id, self.workflow.version, step.id
                    ));
                }
                StepExecutionDescriptor::Subflow { recipe } => {
                    recipe.validate_control_primitives()?
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Checks the execution revision of the recipe and all embedded recipes.
    pub fn require_gate_contract(&self) -> Result<(), String> {
        require_gate_contract_version(self.gate_contract_version).map_err(|error| {
            format!(
                "recipe {}@{}: {error}",
                self.workflow.id, self.workflow.version
            )
        })?;
        for step in self
            .steps
            .iter()
            .chain(self.cleanup.iter().map(|cleanup| &cleanup.step))
        {
            if let StepExecutionDescriptor::Subflow { recipe } = &step.execution {
                recipe.require_gate_contract()?;
            }
        }
        Ok(())
    }
}

/// Marks whether a visited invoke step came from the cleanup section.
pub type IsCleanup = bool;

/// Visits every invoke step in the recipe, including cleanup and nested subflows.
pub fn for_each_invoke_step<F>(recipe: &Recipe, visit: &mut F)
where
    F: FnMut(&RecipeStep, IsCleanup),
{
    for step in &recipe.steps {
        visit_invoke_steps(step, false, visit);
    }
    for cleanup in &recipe.cleanup {
        visit_invoke_steps(&cleanup.step, true, visit);
    }
}

fn visit_invoke_steps<F>(step: &RecipeStep, is_cleanup: IsCleanup, visit: &mut F)
where
    F: FnMut(&RecipeStep, IsCleanup),
{
    match &step.execution {
        StepExecutionDescriptor::Invoke { .. } => visit(step, is_cleanup),
        StepExecutionDescriptor::Subflow { recipe } => for_each_invoke_step(recipe, visit),
        StepExecutionDescriptor::Control { .. } => {}
    }
}

impl GateDecisionRecord {
    /// Returns the original waiting execution within this owning run and step.
    /// Unbound historical decisions have no activation and remain inspection-only.
    pub fn review_execution(&self) -> Result<Option<u32>, String> {
        let n = match (&self.review_id, &self.review_request) {
            (None, None) => return Ok(None),
            (Some(id), None) => id
                .strip_prefix(&format!("{}/{}/", self.run_id, self.step_id))
                .and_then(|s| s.parse::<u32>().ok().filter(|n| n.to_string() == s)),
            (None, Some(r))
                if r.run_id == self.run_id
                    && r.step_id == self.step_id
                    && r.gate_id == self.gate_id =>
            {
                Some(r.execution)
            }
            _ => None,
        };
        n.filter(|n| *n > 0)
            .map(Some)
            .ok_or_else(|| "invalid gate review identity".into())
    }
}

/// Persisted manual-gate decision record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GateDecisionRecord {
    /// Local identity of a plain feedback wait. Omitted from plugin inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<String>,
    /// Record schema version string.
    pub schema: String,
    /// Run id that owns the gate decision.
    pub run_id: String,
    /// Stable gate id.
    pub gate_id: String,
    /// Step id for the gate step.
    pub step_id: String,
    /// Exact runtime-owned review request; required for document-review gates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_request: Option<GateReviewRequest>,
    /// Recorded decision such as `approve` or `reject`.
    pub decision: String,
    /// Optional operator identity recorded for the decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// Optional origin of the actor identity such as `flag` or `env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_source: Option<String>,
    /// Optional operator-supplied rationale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional decision timestamp in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at_ms: Option<u64>,
}

/// Persisted record of materialized run inputs and their provenance.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunInputsRecord {
    /// Record schema version string.
    pub schema: String,
    /// Run id that owns the inputs.
    pub run_id: String,
    /// Workflow identity that defined the input schema.
    pub workflow: WorkflowRef,
    /// Final input values seen by the runtime.
    #[serde(default)]
    pub values: BTreeMap<String, KernelValue>,
    /// Source labels describing where each input value came from.
    #[serde(default)]
    pub sources: BTreeMap<String, String>,
}

/// Compatibility alias for the canonical execution request type.
pub type ExecutionRequest = crate::tep::TepRequest;
/// Compatibility alias for the canonical execution result type.
pub type ExecutionResult = crate::tep::TepResult;
/// Compatibility alias for persisted artifact references.
pub type ArtifactEnvelope = crate::tep::FileRef;
/// Compatibility alias for usage accounting returned by adapters.
pub type UsageEnvelope = crate::tep::InvokeUsage;

/// Persisted output envelope for one completed step execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StepResultEnvelope {
    /// Kernel output value returned by the step.
    #[serde(default)]
    pub output: KernelValue,
    /// Optional content-address checksums associated with persisted outputs.
    #[serde(default)]
    pub checksums: BTreeMap<String, String>,
}

/// Runtime event record emitted during run execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeEvent {
    /// Event kind name.
    pub kind: String,
    /// Run id that emitted the event.
    pub run_id: String,
    /// Optional step id associated with the event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    /// Event timestamp in Unix milliseconds.
    pub timestamp_unix_ms: u64,
    /// Event payload encoded as a kernel value.
    #[serde(default)]
    pub payload: KernelValue,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn invoke_step(id: &str) -> RecipeStep {
        RecipeStep {
            id: id.to_string(),
            execution: StepExecutionDescriptor::Invoke {
                adapter: crate::AdapterKind::Process,
                plugin_id: Some("shell".to_string()),
                plugin: "shell".to_string(),
                action: "echo".to_string(),
                execution_kind: "external".to_string(),
                plugin_version: None,
                plugin_sha256: None,
            },
            with: BTreeMap::new(),
            prompt_binding: None,
            skills_binding: None,
            vars: BTreeMap::new(),
            filesystem_policy: None,
            network_policy: None,
            effective_filesystem_policy: Default::default(),
            effective_filesystem_policy_source: None,
            effective_network_policy: Default::default(),
            effective_network_policy_source: None,
        }
    }

    fn control_step(id: &str) -> RecipeStep {
        RecipeStep {
            id: id.to_string(),
            execution: StepExecutionDescriptor::Control {
                primitive: "control.noop".to_string(),
            },
            with: BTreeMap::new(),
            prompt_binding: None,
            skills_binding: None,
            vars: BTreeMap::new(),
            filesystem_policy: None,
            network_policy: None,
            effective_filesystem_policy: Default::default(),
            effective_filesystem_policy_source: None,
            effective_network_policy: Default::default(),
            effective_network_policy_source: None,
        }
    }

    fn recipe_with(steps: Vec<RecipeStep>, cleanup: Vec<RecipeCleanupStep>) -> Recipe {
        Recipe {
            gate_contract_version: GATE_CONTRACT_VERSION,
            schema: "transist.recipe.v1".to_string(),
            workflow: WorkflowRef {
                id: "demo".to_string(),
                version: "v1".to_string(),
            },
            source_dir: None,
            workspace: None,
            repositories: Vec::new(),
            prerequisites: Default::default(),
            filesystem_policy: None,
            network_policy: None,
            inputs: BTreeMap::new(),
            steps,
            cleanup,
            graph: None,
            capabilities: BTreeMap::new(),
            capabilities_persisted: false,
            documents: Default::default(),
        }
    }

    #[test]
    fn for_each_invoke_step_visits_cleanup_and_nested_subflow_steps() {
        let child = recipe_with(
            vec![invoke_step("child_invoke"), control_step("child_control")],
            Vec::new(),
        );
        let recipe = recipe_with(
            vec![
                invoke_step("root_invoke"),
                RecipeStep {
                    id: "subflow".to_string(),
                    execution: StepExecutionDescriptor::Subflow {
                        recipe: Box::new(child),
                    },
                    with: BTreeMap::new(),
                    prompt_binding: None,
                    skills_binding: None,
                    vars: BTreeMap::new(),
                    filesystem_policy: None,
                    network_policy: None,
                    effective_filesystem_policy: Default::default(),
                    effective_filesystem_policy_source: None,
                    effective_network_policy: Default::default(),
                    effective_network_policy_source: None,
                },
            ],
            vec![RecipeCleanupStep {
                when: vec![CleanupTrigger::Failed],
                step: invoke_step("cleanup_invoke"),
            }],
        );

        let mut visited = Vec::new();
        for_each_invoke_step(&recipe, &mut |step, is_cleanup| {
            visited.push((step.id.clone(), is_cleanup));
        });

        assert_eq!(
            visited,
            vec![
                ("root_invoke".to_string(), false),
                ("child_invoke".to_string(), false),
                ("cleanup_invoke".to_string(), true),
            ]
        );
    }

    #[test]
    fn gate_decision_record_deserializes_legacy_payload_without_actor_fields() {
        let payload = json!({
            "schema": "transist.gate_decision.v1",
            "run_id": "run-1",
            "gate_id": "review",
            "step_id": "review",
            "decision": "approved",
            "reason": "looks good",
            "decided_at_ms": 42
        });

        let record: GateDecisionRecord =
            serde_json::from_value(payload).expect("deserialize legacy gate decision");

        assert_eq!(record.actor, None);
        assert_eq!(record.actor_source, None);
        assert_eq!(record.reason.as_deref(), Some("looks good"));
    }

    fn loop_routing_recipe() -> Recipe {
        let mut owner = control_step("loop");
        owner.with.insert(
            "__transist_loop".into(),
            json!({
                "body_steps": ["body"], "max_iters": 2, "until": "false",
                "max_duration_ms": 1000
            })
            .into(),
        );
        let mut recipe = recipe_with(
            vec![owner, invoke_step("body"), control_step("next")],
            vec![],
        );
        recipe.graph = Some(RecipeGraph {
            loop_routing_version: Some(1),
            entry: "loop".into(),
            max_iterations: None,
            edges: vec![
                RecipeGraphEdge {
                    from: "loop".into(),
                    to: "body".into(),
                    event: "on_success".into(),
                    guard: Some("NOT (false)".into()),
                    r#loop: None,
                    loop_route: Some(RecipeLoopRoute {
                        owner_step_id: "loop".into(),
                        role: RecipeLoopRouteRole::Enter,
                    }),
                },
                RecipeGraphEdge {
                    from: "loop".into(),
                    to: "next".into(),
                    event: "on_success".into(),
                    guard: Some("false".into()),
                    r#loop: None,
                    loop_route: Some(RecipeLoopRoute {
                        owner_step_id: "loop".into(),
                        role: RecipeLoopRouteRole::Exit,
                    }),
                },
                RecipeGraphEdge {
                    from: "body".into(),
                    to: "loop".into(),
                    event: "on_success".into(),
                    guard: None,
                    r#loop: Some(RecipeLoop {
                        while_expr: None,
                        until_expr: None,
                        max_iters: None,
                    }),
                    loop_route: None,
                },
            ],
        });
        recipe
    }

    #[test]
    fn loop_routing_metadata_round_trips_and_terminal_loop_needs_no_exit() {
        let mut recipe = loop_routing_recipe();
        validate_recipe_loop_routing(&recipe).unwrap();
        let bytes = serde_json::to_vec(&recipe).unwrap();
        let restored: Recipe = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(recipe, restored);
        validate_recipe_loop_routing(&restored).unwrap();
        recipe.steps.pop();
        recipe.graph.as_mut().unwrap().edges.remove(1);
        validate_recipe_loop_routing(&recipe).unwrap();
    }

    #[test]
    fn loop_routing_absent_metadata_preserves_legacy_graph_bytes() {
        let bytes = br#"{"entry":"a","edges":[{"from":"a","to":"b","event":"on_success"}],"max_iterations":7}"#;
        let graph: RecipeGraph = serde_json::from_slice(bytes).unwrap();
        assert_eq!(graph.loop_routing_version, None);
        assert_eq!(graph.edges[0].loop_route, None);
        assert_eq!(serde_json::to_vec(&graph).unwrap(), bytes);
    }

    #[test]
    fn loop_routing_explicit_null_and_malformed_metadata_fail_deserialization() {
        for value in [json!(null), json!("1"), json!(-1), json!(1.5), json!({})] {
            let graph = json!({"entry":"a", "loop_routing_version": value});
            assert!(serde_json::from_value::<RecipeGraph>(graph).is_err());
        }
        for value in [
            json!(null),
            json!(1),
            json!({}),
            json!({"owner_step_id":"loop", "role":"repeat"}),
            json!({"owner_step_id":"loop", "role":null}),
            json!({"owner_step_id":"loop"}),
            json!({"role":"enter"}),
            json!({"owner_step_id":null, "role":"enter"}),
            json!({"owner_step_id":"loop", "role":"enter", "extra":true}),
        ] {
            let edge = json!({"from":"a", "to":"b", "event":"on_success", "loop_route":value});
            assert!(serde_json::from_value::<RecipeGraphEdge>(edge).is_err());
        }
    }

    #[test]
    fn loop_routing_rejects_invalid_versions_roles_owners_and_topology() {
        let original = serde_json::to_value(loop_routing_recipe()).unwrap();
        for (pointer, value) in [
            ("/graph/loop_routing_version", json!(0)),
            ("/graph/loop_routing_version", json!(2)),
            ("/graph/entry", json!("missing")),
            ("/graph/edges/0/to", json!("missing")),
            ("/graph/edges/0/from", json!("missing")),
            ("/graph/edges/0/loop_route/owner_step_id", json!("missing")),
            ("/graph/edges/0/loop_route/owner_step_id", json!("body")),
            ("/graph/edges/0/loop_route/owner_step_id", json!("")),
            ("/graph/edges/0/loop_route/role", json!("exit")),
            ("/graph/edges/1/to", json!("body")),
            ("/graph/edges/1/event", json!("on_failure")),
            ("/graph/edges/2/to", json!("next")),
            ("/graph/edges/2/loop", json!(null)),
            ("/steps/1/id", json!("loop")),
            ("/steps/0/with/__transist_loop/body_steps", json!([])),
            ("/steps/0/with/__transist_loop/body_steps", json!(["next"])),
            ("/steps/0/with/__transist_loop/max_iters", json!(0)),
            (
                "/steps/0/execution",
                json!({"kind":"control", "primitive":"control.finish"}),
            ),
            (
                "/steps/0/execution",
                json!({"kind":"invoke", "adapter":"process", "plugin":"shell", "action":"echo", "execution_kind":"external"}),
            ),
        ] {
            let mut invalid = original.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            let recipe: Recipe = serde_json::from_value(invalid).unwrap();
            assert!(
                validate_recipe_loop_routing(&recipe).is_err(),
                "accepted {pointer}"
            );
        }
        for pointer in [
            "/graph/loop_routing_version",
            "/graph/edges/0/loop_route",
            "/graph/edges/1/loop_route",
            "/steps/0/with/__transist_loop",
        ] {
            let mut invalid = original.clone();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            invalid
                .pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(key);
            let recipe: Recipe = serde_json::from_value(invalid).unwrap();
            assert!(
                validate_recipe_loop_routing(&recipe).is_err(),
                "accepted missing {pointer}"
            );
        }
        let mut duplicate = loop_routing_recipe();
        let graph = duplicate.graph.as_mut().unwrap();
        graph.edges.push(graph.edges[0].clone());
        assert!(validate_recipe_loop_routing(&duplicate).is_err());
    }

    #[test]
    fn loop_routing_missing_exit_is_rejected_only_for_marked_graphs() {
        let mut recipe = loop_routing_recipe();
        recipe.graph.as_mut().unwrap().edges.remove(1);
        assert!(validate_recipe_loop_routing(&recipe).is_err());
        recipe.graph.as_mut().unwrap().loop_routing_version = None;
        for edge in &mut recipe.graph.as_mut().unwrap().edges {
            edge.loop_route = None;
        }
        validate_recipe_loop_routing(&recipe).unwrap();
    }

    #[test]
    fn loop_routing_recursively_validates_subflows_and_cleanup_children() {
        for cleanup in [false, true] {
            let mut child = loop_routing_recipe();
            child.graph.as_mut().unwrap().loop_routing_version = Some(9);
            let mut wrapper = control_step("child");
            wrapper.execution = StepExecutionDescriptor::Subflow {
                recipe: Box::new(child),
            };
            let parent = if cleanup {
                recipe_with(
                    vec![],
                    vec![RecipeCleanupStep {
                        when: vec![CleanupTrigger::Failed],
                        step: wrapper,
                    }],
                )
            } else {
                recipe_with(vec![wrapper], vec![])
            };
            assert!(validate_recipe_loop_routing(&parent).is_err());
        }
    }

    #[test]
    fn loop_routing_requires_complete_metadata_for_every_wrapper() {
        let mut recipe = loop_routing_recipe();
        // A second loop is still required to opt in, even if no route names it.
        let mut second = recipe.steps[0].clone();
        second.id = "second".into();
        second.with.insert(
            "__transist_loop".into(),
            json!({"body_steps":["second_body"], "max_iters":2}).into(),
        );
        recipe.steps.extend([second, invoke_step("second_body")]);
        // The first successor remains "next"; the new terminal wrapper is incomplete.
        assert!(validate_recipe_loop_routing(&recipe).is_err());
        let graph = recipe.graph.as_mut().unwrap();
        graph.edges.extend([
            RecipeGraphEdge {
                from: "second".into(),
                to: "second_body".into(),
                event: "on_success".into(),
                guard: Some("true".into()),
                r#loop: None,
                loop_route: Some(RecipeLoopRoute {
                    owner_step_id: "second".into(),
                    role: RecipeLoopRouteRole::Enter,
                }),
            },
            RecipeGraphEdge {
                from: "second_body".into(),
                to: "second".into(),
                event: "on_success".into(),
                guard: None,
                loop_route: None,
                r#loop: Some(RecipeLoop {
                    while_expr: None,
                    until_expr: None,
                    max_iters: None,
                }),
            },
        ]);
        validate_recipe_loop_routing(&recipe).unwrap();
        // Subflow wrappers use the same recipe-local topology contract.
        recipe.steps[0].execution = StepExecutionDescriptor::Subflow {
            recipe: Box::new(recipe_with(vec![control_step("finish")], vec![])),
        };
        validate_recipe_loop_routing(&recipe).unwrap();
    }

    #[test]
    fn gate_decision_record_round_trips_actor_fields() {
        let record = GateDecisionRecord {
            review_id: None,
            review_request: None,
            schema: "transist.gate_decision.v1".to_string(),
            run_id: "run-1".to_string(),
            gate_id: "review".to_string(),
            step_id: "review".to_string(),
            decision: "approved".to_string(),
            actor: Some("Reviewer <reviewer@example.com>".to_string()),
            actor_source: Some("flag".to_string()),
            reason: Some("looks good".to_string()),
            decided_at_ms: Some(42),
        };

        let value = serde_json::to_value(&record).expect("serialize gate decision");

        assert_eq!(value["actor"], "Reviewer <reviewer@example.com>");
        assert_eq!(value["actor_source"], "flag");
    }
}
