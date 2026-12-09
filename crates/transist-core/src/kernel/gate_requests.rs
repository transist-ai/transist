// SPDX-License-Identifier: MPL-2.0
//! Binds offline authorization requests to immutable manual gate waits.

use super::{document_reviews::review_from_result, *};
use crate::ControlStepKind;
use crate::gate_authorization::parse_gate_authorization_request;
use transist_protocol::gate_authorization::{
    GATE_AUTHORIZATION_REQUEST_SCHEMA_V1, GateAuthorizationRequest, GateOutcome,
};

const REQUEST: &str = "gate_authorization_request_bytes";
pub(super) const APPLIED_REQUEST: &str = "applied_gate_request_id";

pub(super) fn has_signed_gate_receipt(store: &dyn RunStorePort, state: &KernelStepState) -> bool {
    state.status == KernelStepStatus::Blocked
        && state.last_result.as_ref().is_some_and(|result| {
            result.status == "blocked"
                && result.execution == state.executions
                && result
                    .output
                    .get(REQUEST)
                    .and_then(serde_json::Value::as_str)
                    .and_then(|raw| parse_gate_authorization_request(raw.as_bytes()).ok())
                    .is_some_and(|request| {
                        !matches!(
                            store.load_accepted_gate_decision(&result.run_id, &request.request_id),
                            Ok(None)
                        )
                    })
        })
}
const DECISIONS: [GateOutcome; 3] = [
    GateOutcome::Approved,
    GateOutcome::Rejected,
    GateOutcome::RequestChanges,
];

pub(super) fn run_gate_floor(run: &PersistedRunRecord) -> bool {
    run.verified_gate_authorization || run.trusted_execution_mode || run.runtime_mode == "governed"
}

impl RuntimeKernel {
    pub(super) fn validate_applied_gate_result(&self, result: &ExecutionResult) -> Result<()> {
        if let Some(id) = result.output.get(APPLIED_REQUEST) {
            let id = id.as_str().context("invalid_gate_acceptance_context")?;
            let (_, projection) = super::gates::accepted_gate_projection(
                self.services.run_store.as_ref(),
                &result.run_id,
                &result.step_id,
                id,
            )?;
            if result
                .output
                .get("decision")
                .and_then(serde_json::Value::as_str)
                != Some(&projection.decision)
            {
                bail!("gate_acceptance_projection_mismatch");
            }
        }
        Ok(())
    }
    pub(super) fn verified_gate_projection(
        &self,
        run: &PersistedRunRecord,
        step: &transist_protocol::RecipeStep,
        state: &KernelStepState,
    ) -> Result<Option<(String, transist_protocol::GateDecisionRecord)>> {
        let Some(previous) = state.last_result.as_ref().filter(|r| {
            r.status == "blocked" && r.execution > state.activation_executions_baseline
        }) else {
            return Ok(None);
        };
        let Some(raw) = previous
            .output
            .get(REQUEST)
            .and_then(serde_json::Value::as_str)
        else {
            return Ok(None);
        };
        let request = parse_gate_authorization_request(raw.as_bytes())?;
        let Some(accepted) = self.load_accepted_gate_evidence(&run.run_id, &request.request_id)?
        else {
            return Ok(None);
        };
        // The current counter can already include an interrupted decision execution.
        // Validate against its last committed wait, never against the retry ordinal.
        let mut waiting_state = state.clone();
        waiting_state.status = KernelStepStatus::Blocked;
        waiting_state.executions = previous.execution;
        let checked = self.waiting_gate_request(run, step, &waiting_state)?;
        if accepted.request.as_bytes() != checked {
            bail!("invalid_gate_acceptance_context");
        }
        let (_, record) = accepted.projection()?;
        Ok(Some((request.request_id, record)))
    }

    pub(super) fn load_accepted_gate_evidence(
        &self,
        run_id: &str,
        request_id: &str,
    ) -> Result<Option<crate::gate_authorization::AcceptedGateDecision>> {
        let store = self.services.run_store.as_ref();
        let Some(raw) = store.load_accepted_gate_decision(run_id, request_id)? else {
            return Ok(None);
        };
        let accepted: crate::gate_authorization::AcceptedGateDecision =
            serde_json::from_slice(&raw).map_err(|_| anyhow::anyhow!("invalid_gate_acceptance"))?;
        let (request, _) = accepted.verify()?;
        if request.run_id != run_id
            || request.request_id != request_id
            || request.installation_id != store.gate_installation_id()?
        {
            bail!("invalid_gate_acceptance_context");
        }
        Ok(Some(accepted))
    }
    pub(super) fn gate_requires_verification(
        &self,
        run: &PersistedRunRecord,
        step: &transist_protocol::RecipeStep,
    ) -> bool {
        run_gate_floor(run)
            || self.posture.operating_mode == crate::RuntimeOperatingMode::Governed
            || matches!(
                step.with.get("verified_authorization"),
                Some(KernelValue::Bool(true))
            )
    }

    pub(super) fn attach_gate_authorization_request(
        &self,
        run: &PersistedRunRecord,
        step: &transist_protocol::RecipeStep,
        state: &KernelStepState,
        result: &mut ExecutionResult,
    ) -> Result<()> {
        if let Some(previous) = state.last_result.as_ref().filter(|previous| {
            previous.status == "blocked"
                && previous.execution > state.activation_executions_baseline
        }) {
            // Legacy waits are not converted by a retry; retain any existing exact bytes.
            if let Some(raw) = previous.output.get(REQUEST) {
                result.output[REQUEST] = raw.clone();
            }
        } else if self.gate_requires_verification(run, step) {
            let request = GateAuthorizationRequest {
                schema: GATE_AUTHORIZATION_REQUEST_SCHEMA_V1.into(),
                request_id: self.services.ids.generate_run_id(),
                installation_id: self.services.run_store.gate_installation_id()?,
                run_id: run.run_id.clone(),
                workflow_id: run.workflow_id.clone(),
                workflow_version: run.workflow_version.clone(),
                step_id: step.id.clone(),
                gate_id: validated_gate_id_for_step(step)?,
                execution: result.execution,
                permitted_decisions: DECISIONS.to_vec(),
                review_request: review_from_result(result)?,
            };
            let raw = serde_json::to_string(&request)?;
            parse_gate_authorization_request(raw.as_bytes())?;
            result.output[REQUEST] = raw.into();
        }
        Ok(())
    }

    /// Reads the exact request bytes for an identified, still-waiting manual gate.
    /// Verifies the waiting execution, pinned context and current document heads.
    pub fn gate_authorization_request(
        &self,
        run_id: &str,
        step_id: &str,
        gate_id: &str,
    ) -> Result<Vec<u8>> {
        let store = self.services.run_store.as_ref();
        let run = store.load_run(run_id)?.context("gate run missing")?;
        if run.run_id != run_id || run.status != KernelRunStatus::Blocked {
            bail!("gate run is not waiting");
        }
        let recipe = self.load_persisted_recipe(run_id, &run)?;
        let step = recipe
            .steps
            .iter()
            .find(|step| {
                step.id == step_id
                    && matches!(
                        &step.execution, StepExecutionDescriptor::Control { primitive }
                        if primitive == ControlStepKind::GateManual.as_wire_str()
                    )
            })
            .context("manual gate not found")?;
        if validated_gate_id_for_step(step)? != gate_id {
            bail!("gate identity mismatch");
        }
        let state = run.steps.get(step_id).context("gate state missing")?;
        self.waiting_gate_request(&run, step, state)
    }

    pub(super) fn waiting_gate_request(
        &self,
        run: &PersistedRunRecord,
        step: &transist_protocol::RecipeStep,
        state: &KernelStepState,
    ) -> Result<Vec<u8>> {
        if state.status != KernelStepStatus::Blocked {
            bail!("gate is not waiting");
        }
        let waiting = state
            .last_result
            .as_ref()
            .filter(|r| {
                r.status == "blocked"
                    && r.execution == state.executions
                    && r.run_id == run.run_id
                    && r.step_id == step.id
            })
            .context("waiting gate execution missing")?;
        let raw = waiting
            .output
            .get(REQUEST)
            .and_then(serde_json::Value::as_str)
            .context("no verified authorization request for this wait")?;
        let request = parse_gate_authorization_request(raw.as_bytes())?;
        let store = self.services.run_store.as_ref();
        if request.execution <= state.activation_executions_baseline
            || request.execution > waiting.execution
            || request.run_id != run.run_id
            || request.step_id != step.id
            || request.gate_id != validated_gate_id_for_step(step)?
            || request.workflow_id != run.workflow_id
            || request.workflow_version != run.workflow_version
            || request.installation_id != store.gate_installation_id()?
            || request.permitted_decisions != DECISIONS
            || request.review_request != review_from_result(waiting)?
        {
            bail!("gate request context mismatch");
        }
        let anchor = store
            .load_step_execution(&run.run_id, &step.id, request.execution)?
            .context("initial gate wait missing")?;
        if anchor.run_id != run.run_id
            || anchor.step_id != step.id
            || anchor.execution != request.execution
            || anchor.status != "blocked"
            || anchor
                .result
                .as_ref()
                .and_then(|result| result.output.get(REQUEST))
                .and_then(serde_json::Value::as_str)
                != Some(raw)
        {
            bail!("gate request differs from the initial wait");
        }
        let current = if request.execution == waiting.execution {
            anchor
        } else {
            store
                .load_step_execution(&run.run_id, &step.id, waiting.execution)?
                .context("current gate wait missing")?
        };
        if current.status != "blocked"
            || serde_json::to_value(current.result)? != serde_json::to_value(Some(waiting))?
        {
            bail!("gate request differs from the committed wait");
        }
        if let Some(review) = &request.review_request {
            self.validate_review_request(step, review)?;
            let heads = store
                .document_store()
                .context("document storage unavailable")?
                .document_heads(&run.run_id)?;
            if review
                .review_documents
                .iter()
                .any(|revision| heads.get(&revision.document) != Some(revision))
            {
                bail!("stale gate review revision");
            }
        }
        Ok(raw.as_bytes().to_vec())
    }
}
