// SPDX-License-Identifier: MPL-2.0
//! Gate-focused inspection helpers.

use super::*;
use transist_compiler::templating::input_refs::render_input_placeholders_lenient;
use transist_core::ports::RunStorePort;
use transist_storage_local::{LocalRunStore, LocalStorageConfig};

/// Render `{{inputs.<key>}}` placeholders inside a `with` value tree against
/// the persisted run's `workflow_inputs`, so inspection consumers (CLI
/// fullscreen, server `/api/v1/...`) see the same concrete strings the
/// runtime would have used at execution time. This is intentionally lenient:
/// missing or non-scalar inputs leave the placeholder untouched instead of
/// failing the inspection request, since `request_summary` is a display
/// surface and must never crash the run-detail view.
fn render_with_for_display(
    value: KernelValue,
    workflow_inputs: &BTreeMap<String, KernelValue>,
) -> KernelValue {
    match value {
        KernelValue::String(raw) => {
            KernelValue::String(render_input_placeholders_lenient(&raw, workflow_inputs))
        }
        KernelValue::Array(items) => KernelValue::Array(
            items
                .into_iter()
                .map(|item| render_with_for_display(item, workflow_inputs))
                .collect(),
        ),
        KernelValue::Object(entries) => KernelValue::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key, render_with_for_display(value, workflow_inputs)))
                .collect(),
        ),
        other => other,
    }
}

pub(crate) fn gate_audit(
    store: &LocalInspectionStore,
    run: &PersistedRunRecord,
    gate: &InspectionGate,
    kind: transist_protocol::runtime::GateKind,
) -> Result<crate::snapshot::GateAudit> {
    use crate::snapshot::{GateAudit, GateVisit};
    use transist_core::gate_authorization::{
        AcceptedGateDecision, VerifiedGateAuthorization, parse_gate_authorization_request,
    };
    use transist_protocol::runtime::GateKind;
    let local = LocalRunStore::new(LocalStorageConfig::new(store.home_dir()));
    let mut visits = BTreeMap::new();
    for execution in store.list_step_executions(&run.run_id, &gate.step_id)? {
        if execution.status != "blocked" {
            continue;
        }
        let result = execution.result.context("missing committed review")?;
        let mut visit = GateVisit {
            execution: execution.execution,
            ..Default::default()
        };
        if kind == GateKind::Signoff {
            let raw = result.output["gate_authorization_request_bytes"]
                .as_str()
                .context("missing authorization request")?;
            let request = parse_gate_authorization_request(raw.as_bytes())?;
            if request.run_id != run.run_id
                || request.step_id != gate.step_id
                || request.gate_id != gate.gate_id
                || request.workflow_id != run.workflow_id
                || request.workflow_version != run.workflow_version
                || request.installation_id != local.gate_installation_id()?
            {
                anyhow::bail!("authorization request differs from owning gate");
            }
            if request.execution != execution.execution {
                continue;
            }
            if let Some(bytes) =
                local.load_accepted_gate_decision(&run.run_id, &request.request_id)?
            {
                let receipt: AcceptedGateDecision = serde_json::from_slice(&bytes)?;
                let (_, decision) = receipt.projection()?;
                if receipt.request != raw {
                    anyhow::bail!("receipt differs from committed request");
                }
                visit.verified = Some(VerifiedGateAuthorization::from_receipt(&receipt, &request));
                visit.signed_decision = Some(receipt.signed_decision);
                visit.decision = Some(decision);
            }
            visit.request = Some(raw.to_owned());
            visit.request_id = Some(request.request_id);
            visit.review_request = request.review_request;
        } else if let Some(raw) = result.output.get("review_request") {
            let request: transist_protocol::GateReviewRequest =
                serde_json::from_value(raw.clone())?;
            if request.execution != execution.execution {
                continue;
            }
            visit.review_request = Some(request);
        } else {
            let id = result.output["review_id"]
                .as_str()
                .context("missing review ID")?;
            if id != format!("{}/{}/{}", run.run_id, gate.step_id, execution.execution) {
                continue;
            }
            visit.review_id = Some(id.to_owned());
        }
        visits.insert(visit.execution, visit);
    }
    if kind == GateKind::Feedback {
        for bytes in
            local.load_gate_decision_history(store.home_dir(), &run.run_id, &gate.gate_id)?
        {
            let decision: GateDecisionRecord = serde_json::from_slice(&bytes)?;
            let ordinal = decision
                .review_execution()
                .map_err(anyhow::Error::msg)?
                .context("missing feedback activation")?;
            let visit = visits
                .get_mut(&ordinal)
                .context("feedback decision has no committed wait")?;
            if decision.run_id != run.run_id
                || decision.step_id != gate.step_id
                || decision.gate_id != gate.gate_id
                || decision.review_request != visit.review_request
                || decision.review_id != visit.review_id
                || visit.decision.is_some()
            {
                anyhow::bail!("feedback history does not match the committed review");
            }
            visit.decision = Some(decision);
        }
    }
    Ok(GateAudit {
        workflow_id: run.workflow_id.clone(),
        workflow_version: run.workflow_version.clone(),
        kind,
        visits: visits.into_values().collect(),
    })
}

pub(crate) fn build_gates(
    store: &LocalInspectionStore,
    record: &PersistedRunRecord,
    run_id: &str,
) -> Result<Vec<InspectionGate>> {
    let recipe = match store.load_run_recipe(run_id)? {
        Some(recipe) => recipe,
        None => return Ok(Vec::new()),
    };
    let mut all_decisions = store.list_gate_decisions(run_id)?;
    let current_contract =
        record.gate_contract_version == transist_protocol::runtime::GATE_CONTRACT_VERSION;
    if current_contract {
        for d in &all_decisions {
            d.review_execution()
                .map_err(anyhow::Error::msg)?
                .context("missing feedback activation")?;
        }
        all_decisions.sort_by_key(|d| d.review_execution().ok().flatten());
    }
    // Consumed history must still agree with each immutable completion, including
    // when a history file has been removed entirely from the enumeration above.
    for step in &recipe.steps {
        if transist_protocol::gate_review_documents(step)
            .map_err(anyhow::Error::msg)?
            .is_empty()
        {
            continue;
        }
        for execution in store.list_step_executions(run_id, &step.id)? {
            if let Some(value) = execution
                .result
                .as_ref()
                .and_then(|r| r.output.get("review_decision"))
            {
                let decision: GateDecisionRecord = serde_json::from_value(value.clone())?;
                if let Some(id) = execution
                    .result
                    .as_ref()
                    .and_then(|r| r.output.get("applied_gate_request_id"))
                    .and_then(serde_json::Value::as_str)
                {
                    let local = LocalRunStore::new(LocalStorageConfig::new(store.home_dir()));
                    let raw = local
                        .load_accepted_gate_decision(run_id, id)?
                        .context("signed review evidence missing")?;
                    let accepted: transist_core::gate_authorization::AcceptedGateDecision =
                        serde_json::from_slice(&raw)?;
                    let (request, projection) = accepted.projection()?;
                    if request.request_id != id
                        || request.installation_id != local.gate_installation_id()?
                        || projection != decision
                    {
                        anyhow::bail!("signed review differs from its immutable acceptance");
                    }
                } else {
                    validate_review_decision(store, &recipe, run_id, &decision)?;
                }
            }
        }
    }
    let mut history_by_gate: BTreeMap<String, Vec<InspectionGateDecision>> = BTreeMap::new();
    for record in &all_decisions {
        validate_review_decision(store, &recipe, run_id, record)?;
        history_by_gate
            .entry(record.gate_id.clone())
            .or_default()
            .push(InspectionGateDecision {
                verified: None,
                review_request: record.review_request.clone(),
                state: normalize_gate_decision(&record.decision).to_string(),
                actor: record.actor.clone(),
                reason: record.reason.clone(),
                decided_at_ms: record.decided_at_ms,
            });
    }
    let mut decisions = BTreeMap::<String, Vec<GateDecisionRecord>>::new();
    for decision in all_decisions {
        decisions
            .entry(decision.gate_id.clone())
            .or_default()
            .push(decision);
    }
    let local = LocalRunStore::new(LocalStorageConfig::new(store.home_dir()));
    let mut verified_by_request = BTreeMap::new();
    for (id, raw) in local.list_accepted_gate_decisions(run_id)? {
        use transist_core::gate_authorization::{AcceptedGateDecision, VerifiedGateAuthorization};
        let accepted: AcceptedGateDecision = serde_json::from_slice(&raw)?;
        let (request, projection) = accepted.projection()?;
        if request.request_id != id
            || request.run_id != run_id
            || request.installation_id != local.gate_installation_id()?
            || !recipe.steps.iter().any(|step| {
                is_manual_gate_step(step)
                    && step.id == request.step_id
                    && gate_id_for_step(step) == request.gate_id
            })
        {
            anyhow::bail!("invalid gate acceptance identity");
        }
        let view = InspectionGateDecision {
            verified: Some(VerifiedGateAuthorization::from_receipt(&accepted, &request)),
            review_request: projection.review_request,
            state: normalize_gate_decision(&projection.decision).into(),
            actor: projection.actor,
            reason: projection.reason,
            decided_at_ms: projection.decided_at_ms,
        };
        history_by_gate
            .entry(request.gate_id.clone())
            .or_default()
            .push(view.clone());
        verified_by_request.insert(id, (request, view));
    }
    for entries in history_by_gate.values_mut() {
        if current_contract {
            entries.sort_by_key(|entry| entry.verified.as_ref().map(|v| v.execution));
        } else {
            entries.sort_by_key(|entry| entry.decided_at_ms.unwrap_or(0));
        }
    }

    let mut gates = Vec::new();
    for step in &recipe.steps {
        let Some(kind) = transist_protocol::runtime::GateKind::from_execution(&step.execution)
        else {
            continue;
        };
        let gate_id = gate_id_for_step(step);
        let step_state = record.steps.get(&step.id);
        let skip = if kind == transist_protocol::runtime::GateKind::Signoff {
            step_state
                .and_then(|state| state.last_result.as_ref())
                .and_then(|result| {
                    match result
                        .output
                        .get(transist_core::GATE_MODE_SKIP)
                        .and_then(serde_json::Value::as_str)
                    {
                        Some("standalone") => Some("skipped_standalone"),
                        Some("development") => Some("skipped_development"),
                        _ => None,
                    }
                })
        } else {
            None
        };
        let mut current_request = None;
        let mut applied_request = None;
        if let Some(state) = step_state
            && let Some(result) = &state.last_result
        {
            if result.status == "blocked" {
                current_request = match result
                    .output
                    .get("gate_authorization_request_bytes")
                    .and_then(serde_json::Value::as_str)
                {
                    Some(raw) => Some(raw.as_bytes().to_vec()),
                    None => local.load_upgraded_gate_request(run_id, &step.id)?,
                }
                .map(|raw| {
                    transist_core::gate_authorization::parse_gate_authorization_request(&raw)
                })
                .transpose()?;
            }
            applied_request = result
                .output
                .get("applied_gate_request_id")
                .and_then(serde_json::Value::as_str);
        }
        let selected_request = current_request
            .as_ref()
            .map(|request| request.request_id.as_str())
            .or(applied_request);
        let verified_decision = selected_request
            .and_then(|id| verified_by_request.get(id))
            .filter(|(request, _)| {
                request.step_id == step.id
                    && request.gate_id == gate_id
                    && current_request
                        .as_ref()
                        .is_none_or(|current| current == request)
            })
            .map(|(_, decision)| decision.clone());
        let candidates = decisions.get(&gate_id).into_iter().flatten();
        let decision = if current_contract {
            None
        } else {
            candidates.clone().max_by_key(|d| d.decided_at_ms)
        };
        let document_gate = !transist_protocol::gate_review_documents(step)
            .map_err(anyhow::Error::msg)?
            .is_empty();
        let status = step_state
            .filter(|state| state.status == KernelStepStatus::Blocked)
            .map(|_| "blocked".to_string())
            .or_else(|| {
                step_state.and_then(|state| {
                    let decision = state
                        .last_result
                        .as_ref()
                        .and_then(|result| result.output.get("decision"))
                        .and_then(serde_json::Value::as_str);
                    decision.map(|value| normalize_gate_decision(value).to_string())
                })
            })
            .or_else(|| {
                decision.map(|decision| normalize_gate_decision(&decision.decision).to_string())
            })
            .unwrap_or_else(|| "pending".to_string());
        let mut request_summary: BTreeMap<_, _> = step
            .with
            .iter()
            // Authored guidance is untrusted. These keys describe runtime-owned
            // commits only; never let authored values create review links/counts.
            .filter(|(key, _)| {
                !matches!(
                    key.as_str(),
                    "review_request" | "review_document_count" | "review_decision" | "review_id"
                )
            })
            .map(|(key, value)| {
                (
                    key.clone(),
                    render_with_for_display(value.clone(), &record.workflow_inputs),
                )
            })
            .collect();
        if kind == transist_protocol::runtime::GateKind::Feedback
            && !document_gate
            && let Some(id) = step_state
                .filter(|state| state.status == KernelStepStatus::Blocked)
                .and_then(|state| state.last_result.as_ref())
                .and_then(|result| result.output.get("review_id"))
                .and_then(serde_json::Value::as_str)
        {
            request_summary.insert("review_id".into(), KernelValue::String(id.to_owned()));
        }
        let mut current_review = None;
        if let Some(state) = step_state.filter(|_| document_gate)
            && let Some(projected) = &state.last_result
            // The new execution can be committed before the running projection is updated.
            && !(state.status == KernelStepStatus::Running && projected.execution < state.executions)
        {
            let executions = store.list_step_executions(run_id, &step.id)?;
            if let Some(committed) = executions.iter().find(|e| e.execution == state.executions)
                && let Some(result) = &committed.result
                && let Some(value) = result.output.get("review_request")
            {
                let request: transist_protocol::GateReviewRequest =
                    serde_json::from_value(value.clone())?;
                let original = executions
                    .iter()
                    .find(|e| e.execution == request.execution)
                    .context("missing immutable gate review request")?;
                if request.run_id != run_id
                    || request.step_id != step.id
                    || request.gate_id != gate_id
                    || request.schema != "transist.gate_review_request.v1"
                    || original.status != "blocked"
                    || request.execution <= state.activation_executions_baseline
                    || serde_json::to_value(&state.last_result)?
                        != serde_json::to_value(&committed.result)?
                    || original
                        .result
                        .as_ref()
                        .and_then(|r| r.output.get("review_request"))
                        != Some(value)
                    || request
                        .review_documents
                        .iter()
                        .map(|r| r.document.clone())
                        .collect::<Vec<_>>()
                        != transist_protocol::gate_review_documents(step)
                            .map_err(anyhow::Error::msg)?
                {
                    anyhow::bail!("invalid committed gate review request");
                }
                request_summary.insert(
                    "review_request".into(),
                    KernelValue::from_json(value.clone()),
                );
                request_summary.insert(
                    "review_document_count".into(),
                    KernelValue::from_json(request.review_documents.len().into()),
                );
                current_review = Some(request);
            }
        }
        // A completion follows its committed wait. The operator's timestamp can
        // move backwards, so it cannot identify which visit was completed.
        let decision = if current_contract && kind == transist_protocol::runtime::GateKind::Feedback
        {
            let mut plain_id = None;
            if !document_gate
                && let Some(state) = step_state
                && let Some(result) = &state.last_result
            {
                if result.status == "blocked" {
                    plain_id = result
                        .output
                        .get("review_id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                } else if result.output.get("decision").is_some() {
                    let executions = store.list_step_executions(run_id, &step.id)?;
                    let committed = executions
                        .iter()
                        .find(|e| e.execution == result.execution)
                        .and_then(|e| e.result.as_ref())
                        .context("missing feedback completion")?;
                    if committed.output != result.output {
                        anyhow::bail!("feedback projection differs from committed completion");
                    }
                    plain_id = executions
                        .into_iter()
                        .filter(|e| {
                            e.status == "blocked"
                                && e.execution > state.activation_executions_baseline
                                && e.execution < result.execution
                        })
                        .max_by_key(|e| e.execution)
                        .and_then(|e| e.result)
                        .and_then(|r| r.output.get("review_id")?.as_str().map(str::to_owned));
                }
            }
            let mut matching = candidates.filter(|d| {
                d.step_id == step.id
                    && d.run_id == run_id
                    && if document_gate {
                        current_review.is_some() && d.review_request == current_review
                    } else {
                        plain_id.is_some() && d.review_id == plain_id
                    }
            });
            let selected = matching.next();
            if matching.next().is_some() {
                anyhow::bail!("ambiguous feedback for current review");
            }
            if !document_gate
                && let Some(result) = step_state.and_then(|state| state.last_result.as_ref())
                && result.output.get("decision").is_some()
            {
                let d = selected.context("missing completed feedback history")?;
                let output = &result.output;
                if output["decision"] != d.decision
                    || output["actor"] != serde_json::json!(d.actor)
                    || output["actor_source"] != serde_json::json!(d.actor_source)
                    || output["reason"] != serde_json::json!(d.reason)
                    || output["decided_at_ms"] != serde_json::json!(d.decided_at_ms)
                {
                    anyhow::bail!("feedback history differs from committed completion");
                }
            }
            selected
        } else {
            decision
        };
        let decision = decision.filter(|decision| {
            !document_gate
                || current_review
                    .as_ref()
                    .is_some_and(|request| decision.review_request.as_ref() == Some(request))
        });
        let status = if let Some(skip) = skip {
            skip.into()
        } else if document_gate && current_review.is_none() {
            match step_state.map(|s| s.status) {
                Some(KernelStepStatus::Failed) => "failed".into(),
                Some(KernelStepStatus::Canceled) => "canceled".into(),
                _ => "pending".into(),
            }
        } else {
            status
        };
        gates.push(InspectionGate {
            kind: (recipe.gate_contract_version
                == transist_protocol::runtime::GATE_CONTRACT_VERSION)
                .then_some(kind),
            gate_id: gate_id.clone(),
            status,
            step_id: step.id.clone(),
            created_at_ms: step_state.and_then(|state| state.started_at_ms),
            decision: if skip.is_some() {
                None
            } else {
                verified_decision.or_else(|| {
                    decision
                        .filter(|_| selected_request.is_none())
                        .map(|decision| InspectionGateDecision {
                            verified: None,
                            review_request: decision.review_request.clone(),
                            state: normalize_gate_decision(&decision.decision).to_string(),
                            actor: decision.actor.clone(),
                            reason: decision.reason.clone(),
                            decided_at_ms: decision.decided_at_ms,
                        })
                })
            },
            decision_history: history_by_gate.get(&gate_id).cloned().unwrap_or_default(),
            request_summary,
        });
    }
    Ok(gates)
}

fn validate_review_decision(
    store: &LocalInspectionStore,
    recipe: &Recipe,
    run_id: &str,
    decision: &GateDecisionRecord,
) -> Result<()> {
    let step = recipe.steps.iter().find(|step| step.id == decision.step_id);
    let document_gate = step
        .map(transist_protocol::gate_review_documents)
        .transpose()
        .map_err(anyhow::Error::msg)?
        .is_some_and(|names| !names.is_empty());
    if decision.review_request.is_none() && !document_gate {
        return Ok(());
    }
    let step = step.context("review decision gate step missing")?;
    let request = decision
        .review_request
        .as_ref()
        .context("document decision lost its review request")?;
    let executions = store.list_step_executions(run_id, &step.id)?;
    let original = executions
        .iter()
        .find(|e| e.execution == request.execution)
        .context("review decision request execution missing")?;
    if !document_gate
        || decision.schema != "transist.gate_decision.v1"
        || decision.run_id != run_id
        || !matches!(
            decision.decision.as_str(),
            "approved" | "rejected" | "request_changes"
        )
        || request.schema != "transist.gate_review_request.v1"
        || request.run_id != run_id
        || request.step_id != step.id
        || request.gate_id != decision.gate_id
        || decision.gate_id != gate_id_for_step(step)
        || original.status != "blocked"
        || original
            .result
            .as_ref()
            .and_then(|r| r.output.get("review_request"))
            != Some(&serde_json::to_value(request)?)
        || request
            .review_documents
            .iter()
            .map(|r| r.document.clone())
            .collect::<Vec<_>>()
            != transist_protocol::gate_review_documents(step).map_err(anyhow::Error::msg)?
    {
        anyhow::bail!("invalid document review decision identity or immutable request");
    }
    let run_store = LocalRunStore::new(LocalStorageConfig::new(store.home_dir()));
    let history = run_store
        .load_gate_decision_history(store.home_dir(), run_id, &decision.gate_id)?
        .into_iter()
        .map(|raw| serde_json::from_slice::<GateDecisionRecord>(&raw).map_err(Into::into))
        .collect::<Result<Vec<_>>>()?;
    let matching: Vec<_> = history
        .iter()
        .filter(|record| record.review_request.as_ref() == Some(request))
        .collect();
    if matching.len() != 1 || matching[0] != decision {
        anyhow::bail!("document review decision differs from its exact immutable history");
    }
    let request_value = serde_json::to_value(request)?;
    for execution in &executions {
        let Some(result) = &execution.result else {
            continue;
        };
        if result.output.get("review_request") != Some(&request_value)
            || result.output.get("applied_gate_request_id").is_some()
        {
            continue;
        }
        if result.output.get("decision").is_some() || result.output.get("review_decision").is_some()
        {
            let committed: GateDecisionRecord = serde_json::from_value(
                result
                    .output
                    .get("review_decision")
                    .context("decided gate completion lost its full review decision")?
                    .clone(),
            )?;
            if committed != *decision
                || result
                    .output
                    .get("decision")
                    .and_then(serde_json::Value::as_str)
                    != Some(decision.decision.as_str())
            {
                anyhow::bail!(
                    "document review history differs from its immutable completion decision"
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn is_manual_gate_step(step: &RecipeStep) -> bool {
    matches!(
        &step.execution,
        transist_protocol::StepExecutionDescriptor::Control { primitive }
            if transist_protocol::runtime::GateKind::from_primitive(primitive).is_some()
    )
}

pub(crate) fn gate_id_for_step(step: &RecipeStep) -> String {
    // Inspection reads recipes that already passed run-birth gate-id
    // validation, so the effective id is the authored value verbatim (never
    // trimmed) or the validated step id when absent. Fall back to step id only
    // for display robustness on legacy records.
    match step.with.get("gate_id") {
        Some(KernelValue::String(value)) if !value.trim().is_empty() => value.clone(),
        _ => step.id.clone(),
    }
}

pub(crate) fn normalize_gate_decision(raw: &str) -> &str {
    match raw {
        "approved" => "approved",
        "rejected" => "rejected",
        "request_changes" => "request_changes",
        _ => "blocked",
    }
}
