// SPDX-License-Identifier: MPL-2.0
use anyhow::{Context, Result};
use serde_json::{Value, to_string_pretty};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

use crate::cli::CliUiMode;
use crate::commands::dispatch::{filter_runs_show_steps, reentry_runner_action_for_run};
use crate::display::summary::{
    ResolvedSuggestedAction, RunsShowStepFilter, SuggestedActionExecution, SuggestedActionOutcome,
};
use crate::prompt::{PromptInputOutcome, PromptUi};

#[derive(Debug)]
struct GatePathProblem(&'static str);

impl std::fmt::Display for GatePathProblem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for GatePathProblem {}

#[derive(Clone, Copy)]
enum GateFile {
    ExportRequest,
    SignedDecision,
}

impl GateFile {
    fn title(self) -> &'static str {
        match self {
            Self::ExportRequest => "Export review request — destination file path",
            Self::SignedDecision => "Submit signed decision — signed file path",
        }
    }

    fn open_error(self, error: std::io::Error, path: &Path) -> anyhow::Error {
        let problem = match (self, error.kind()) {
            (Self::ExportRequest, ErrorKind::AlreadyExists) => {
                "File already exists. Choose another filename."
            }
            (Self::ExportRequest, ErrorKind::NotFound) => "Destination directory does not exist.",
            (Self::ExportRequest, ErrorKind::PermissionDenied) => "Cannot write to this directory.",
            (Self::SignedDecision, ErrorKind::NotFound) => "File does not exist.",
            (Self::SignedDecision, ErrorKind::PermissionDenied) => "Cannot read this file.",
            (_, ErrorKind::NotADirectory) => "A parent path is not a directory.",
            (_, ErrorKind::IsADirectory) => "Enter a file path, not a directory.",
            (_, ErrorKind::InvalidInput) => "Enter a valid file path.",
            _ => return anyhow::Error::new(error).context(format!("Cannot open {path:?}")),
        };
        anyhow::Error::new(error).context(GatePathProblem(problem))
    }
}

fn with_gate_path<T>(
    prompt: &mut dyn PromptUi,
    file: GateFile,
    ui_mode: CliUiMode,
    mut operation: impl FnMut(&mut dyn PromptUi, &Path) -> Result<T>,
) -> Result<Option<T>> {
    let mut initial = String::new();
    let mut error = None;
    let directory = std::env::current_dir()?;
    loop {
        let outcome = match ui_mode {
            CliUiMode::Tui => prompt.prompt_file_path(file.title(), &directory, &initial, error)?,
            CliUiMode::Plain => prompt.prompt_optional_reason(file.title())?,
        };
        let PromptInputOutcome::Submitted(input) = outcome else {
            return Ok(None);
        };
        let path = input.trim();
        if path.is_empty() {
            return Ok(None);
        }
        let resolved = match (ui_mode, file) {
            (CliUiMode::Tui, _) => {
                resolve_gate_path(Path::new(path), &directory, std::env::home_dir().as_deref())
            }
            (CliUiMode::Plain, GateFile::ExportRequest) => Ok(std::path::absolute(path)?),
            (CliUiMode::Plain, GateFile::SignedDecision) => Ok(PathBuf::from(path)),
        };
        match resolved.and_then(|path| operation(prompt, &path)) {
            Ok(value) => return Ok(Some(value)),
            Err(failure) => match (ui_mode, failure.downcast_ref::<GatePathProblem>()) {
                (CliUiMode::Tui, Some(problem)) => {
                    error = Some(problem.0);
                    initial = input;
                }
                _ => return Err(failure),
            },
        }
    }
}

fn resolve_gate_path(path: &Path, directory: &Path, home: Option<&Path>) -> Result<PathBuf> {
    if let Ok(relative) = path.strip_prefix("~") {
        let home = home
            .filter(|home| home.is_absolute())
            .context(GatePathProblem("Cannot resolve ~. Enter an absolute path."))?;
        return Ok(home.join(relative));
    }
    Ok(directory.join(path))
}

pub(crate) fn export_verified_gate(
    context: &transist::TransistContext,
    prompt: &mut dyn PromptUi,
    run_id: &str,
    ui_mode: CliUiMode,
) -> Result<()> {
    use std::io::Write;
    let file = GateFile::ExportRequest;
    let result = with_gate_path(prompt, file, ui_mode, |_, path| {
        let raw = context.gate_authorization_request(run_id, None)?;
        let request = transist::parse_gate_authorization_request(&raw)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| file.open_error(error, path))?
            .write_all(&raw)
            .with_context(|| format!("Write request file {path:?}"))?;
        Ok(format!(
            "Saved to {path:?}\nSHA-256: {}\nWorkflow: {}@{}\nGate: {}\n\nReview the request, then use transist-admin gate sign on the signing machine.\nUse the SHA-256 shown here as --expected-sha256.",
            transist::gate_authorization_request_digest(&raw),
            request.workflow_id,
            request.workflow_version,
            request.gate_id
        ))
    });
    match result {
        Ok(Some(message)) => prompt.present_paged_text("Review request exported", &message),
        Ok(None) => Ok(()),
        Err(error) => prompt.present_paged_text("Request export failed", &format!("{error:#}")),
    }
}

pub(crate) fn accept_verified_gate(
    context: &transist::TransistContext,
    prompt: &mut dyn PromptUi,
    run_id: &str,
    ui_mode: CliUiMode,
) -> Result<Option<(String, Option<String>)>> {
    use std::io::Read;
    let file = GateFile::SignedDecision;
    let result = with_gate_path(prompt, file, ui_mode, |prompt, path| {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|error| file.open_error(error, path))?
            .take(transist::MAX_SIGNED_DECISION_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| file.open_error(error, path))?;
        let decision = context.preview_signed_gate_target(run_id, &bytes)?;
        if !prompt.confirm_suggested_action(
            "Submit signed decision",
            &format!(
                "Gate: {:?}\nDecision: {}\nReason: {:?}\n\nAcceptance can resume the run.",
                decision.gate_id,
                serde_json::to_string(&decision.decision)?,
                decision.reason,
            ),
        )? {
            return Ok(None);
        }
        // Check the same bytes and current wait again after the confirmation dialog.
        context.preview_signed_gate_target(run_id, &bytes)?;
        let outcome = context.submit_signed_gate_decision(&bytes)?;
        let (receipt, root) = outcome.value;
        let status = if root.is_some() {
            "Decision accepted"
        } else {
            "Already accepted; no new re-entry"
        };
        let mut message = format!(
            "{status}\nRequest ID: {}\nOwning run: {}\nAcceptance time (ms): {}",
            decision.request_id, decision.run_id, receipt.accepted_at_ms
        );
        if let Some(warning) = outcome.lease_release_warning {
            message.push_str(&format!("\nLease release warning: {}", warning.message));
        }
        Ok(Some((message, root)))
    });
    match result {
        Ok(accepted) => Ok(accepted.flatten()),
        Err(error) => {
            prompt.present_paged_text("Signed decision not accepted", &format!("{error:#}"))?;
            Ok(None)
        }
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)] // Keep the gate tests next to their shared handlers.
mod verified_gate_tests {
    use super::*;
    use crate::prompt::scripted::ScriptedPrompt;

    #[test]
    fn gate_dialog_resolves_home_absolute_and_relative_paths() {
        let directory = Path::new("/work/project");
        let home = Path::new("/users/operator");
        for (input, expected) in [
            ("~/Downloads/a b.json", "/users/operator/Downloads/a b.json"),
            ("/tmp/request.json", "/tmp/request.json"),
            ("request.json", "/work/project/request.json"),
            ("./requests/file.json", "/work/project/requests/file.json"),
            ("../request.json", "/work/project/../request.json"),
            ("~other/file.json", "/work/project/~other/file.json"),
        ] {
            assert_eq!(
                resolve_gate_path(Path::new(input), directory, Some(home)).unwrap(),
                Path::new(expected)
            );
        }
        assert!(resolve_gate_path(Path::new("~/request.json"), directory, None).is_err());
    }

    #[test]
    fn gate_split_operator_nested_gate_menu_exports_exact_request_and_blocks_wrong_signed_target() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use serde_json::json;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Governed).unwrap();
        std::fs::write(home.join("policy/workflows/demo.yaml"), "schema: transist.policy_fragment.v1\ngrant_sets:\n  signoff:\n    capabilities:\n    - {capability: approval, resource: demo-module-child/review, operations: [request, decide]}\nworkflow_grants:\n- {workflow: demo@0.1.0, use: [signoff]}\n").unwrap();
        let flow = tmp.path().join("workflow.yaml");
        std::fs::write(&flow, "schema: transist.flow.v1\nid: demo\nversion: 0.1.0\nmodules:\n  child: {path: child.yaml}\nsteps:\n- id: child\n  module: child\n").unwrap();
        std::fs::write(tmp.path().join("child.yaml"), "schema: transist.module.v1\nid: child\nversion: 0.1.0\nsteps:\n- id: review\n  control: control.gate.signoff\n").unwrap();
        let key = tmp.path().join("workload.key");
        let public = tmp.path().join("workload.pub");
        transist_admin::generate_key("fixture-workload", &key).unwrap();
        transist_admin::export_public_key(&key, &public).unwrap();
        transist::import_trust_root_file(&home, &public).unwrap();
        transist_admin::sign_workflow(&flow, &key, &transist::signature_sidecar_path(&flow))
            .unwrap();
        let context = transist::TransistContext::with_home(tmp.path(), &home);
        context.compile_flow_file(&flow).unwrap();
        context
            .prepare_workflow("demo@0.1.0", Some("gate-run"), Default::default())
            .unwrap();
        assert_eq!(
            context.run_started_run("gate-run").unwrap().status,
            "blocked"
        );
        let (detail, actionable) =
            crate::actionable::resolve_actionable_run_with_root(&context.inspection(), "gate-run")
                .unwrap()
                .unwrap();
        let summary = crate::display::summary::build_blocked_summary_content(
            &context,
            &detail,
            "gate-run",
            &actionable,
        )
        .unwrap();
        assert!(
            summary
                .body_lines
                .iter()
                .any(|line| line == "Signed decision required.")
        );
        assert!(matches!(
            summary.suggested_actions[0].execution,
            SuggestedActionExecution::ExportGateRequest { .. }
        ));
        assert!(matches!(
            summary.suggested_actions[1].execution,
            SuggestedActionExecution::SubmitGateDecision { .. }
        ));
        assert!(
            summary
                .suggested_actions
                .iter()
                .all(|action| !action.display_command.contains("--actor"))
        );
        let mut prompt = ScriptedPrompt::default();
        let request_path = tmp.path().join("request.json");
        let second_path = tmp.path().join("second.json");
        let existing_path = tmp.path().join("existing.json");
        let missing_parent = tmp.path().join("missing/never-created.json");
        std::fs::write(&existing_path, b"keep existing contents").unwrap();
        for path in [&request_path, &missing_parent, &existing_path, &second_path] {
            prompt.reasons.push_back(Some(path.display().to_string()));
        }
        export_verified_gate(&context, &mut prompt, "gate-run", CliUiMode::Tui).unwrap();
        export_verified_gate(&context, &mut prompt, "gate-run", CliUiMode::Tui).unwrap();
        let request_bytes = std::fs::read(&request_path).unwrap();
        assert_eq!(std::fs::read(second_path).unwrap(), request_bytes);
        assert_eq!(
            std::fs::read(&existing_path).unwrap(),
            b"keep existing contents"
        );
        assert!(!missing_parent.parent().unwrap().exists());
        assert_eq!(
            prompt.file_path_prompts[2].0,
            missing_parent.to_str().unwrap()
        );
        assert_eq!(
            prompt.file_path_prompts[2].1.as_deref(),
            Some("Destination directory does not exist.")
        );
        assert_eq!(
            prompt.file_path_prompts[3].0,
            existing_path.to_str().unwrap()
        );
        assert_eq!(
            prompt.file_path_prompts[3].1.as_deref(),
            Some("File already exists. Choose another filename.")
        );
        assert_eq!(
            prompt.paged_text_presentations[1].0,
            "Review request exported"
        );
        assert!(
            prompt.paged_text_presentations[0]
                .1
                .contains(&transist::gate_authorization_request_digest(&request_bytes))
        );
        let request = transist::parse_gate_authorization_request(&request_bytes).unwrap();
        assert_eq!(request.run_id, "gate-run__child");
        let schema = "transist.signed_gate_decision.v1";
        let payload = json!({"schema":schema,"request_id":"older-wait","request_sha256":transist::gate_authorization_request_digest(&request_bytes),
            "installation_id":request.installation_id,"run_id":request.run_id,"gate_id":request.gate_id,"key_id":"00".repeat(32),
            "decision":"approved","reason":"fixture","signed_at_ms":1});
        let file = tmp.path().join("signed.json");
        std::fs::write(&file, json!({"schema":schema,"payload":STANDARD.encode(payload.to_string()),"signature":STANDARD.encode([0;64])}).to_string()).unwrap();
        let missing_file = tmp.path().join("missing-signed.json");
        prompt
            .reasons
            .push_back(Some(missing_file.display().to_string()));
        prompt.reasons.push_back(Some(file.display().to_string()));
        prompt.action_confirmations.push_back(true);
        assert!(
            accept_verified_gate(&context, &mut prompt, "gate-run", CliUiMode::Tui)
                .unwrap()
                .is_none()
        );
        assert_eq!(prompt.action_confirmations.len(), 1);
        assert_eq!(
            prompt.file_path_prompts[5].0,
            missing_file.to_str().unwrap()
        );
        assert_eq!(
            prompt.file_path_prompts[5].1.as_deref(),
            Some("File does not exist.")
        );
        assert!(
            prompt
                .paged_text_presentations
                .last()
                .unwrap()
                .1
                .contains("does not match")
        );
        let mut canceled = ScriptedPrompt::default();
        canceled
            .reasons
            .push_back(Some(missing_parent.display().to_string()));
        canceled.reasons.push_back(None);
        export_verified_gate(&context, &mut canceled, "gate-run", CliUiMode::Tui).unwrap();
        assert_eq!(canceled.file_path_prompts.len(), 2);
        assert!(canceled.paged_text_presentations.is_empty());
        assert!(!missing_parent.exists());
    }
}

use super::build_cleanup_result_page;
use super::failed_step_inspection::{
    build_failed_step_details_page, build_failed_step_events_page, build_failed_step_stderr_page,
};

fn load_then_present_json<T>(
    prompt: &mut dyn PromptUi,
    loading_message: &str,
    title: String,
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<SuggestedActionOutcome>
where
    T: serde::Serialize + Send + 'static,
{
    let value = crate::prompt::run_with_loading_feedback(prompt, loading_message, operation)?;
    prompt.present_paged_text(&title, &to_string_pretty(&value)?)?;
    Ok(SuggestedActionOutcome::ReopenPicker)
}

fn load_then_present_text(
    prompt: &mut dyn PromptUi,
    loading_message: &str,
    operation: impl FnOnce() -> Result<(String, String)> + Send + 'static,
) -> Result<SuggestedActionOutcome> {
    let (title, body) =
        crate::prompt::run_with_loading_feedback(prompt, loading_message, operation)?;
    prompt.present_paged_text(&title, &body)?;
    Ok(SuggestedActionOutcome::ReopenPicker)
}

/// Spawns a detached runner for the given action and (on a TTY) re-attaches
/// the run-detail viewer pointed at the resulting root run id.
fn spawn_detached_action_and_attach(
    context: &transist::TransistContext,
    prompt: &mut dyn PromptUi,
    runner_action: crate::runner::RunnerAction,
    ui_mode: CliUiMode,
) -> Result<SuggestedActionOutcome> {
    let _ = crate::runner::spawn_and_attach(context, prompt, &runner_action, ui_mode)?;
    Ok(SuggestedActionOutcome::Completed(false))
}

pub(crate) fn execute_suggested_action(
    context: &transist::TransistContext,
    prompt: &mut dyn PromptUi,
    interrupt_flag: &Arc<AtomicBool>,
    action: &ResolvedSuggestedAction,
    allow_interactive_picker: bool,
    ui_mode: CliUiMode,
) -> Result<SuggestedActionOutcome> {
    match &action.execution {
        SuggestedActionExecution::ExportGateRequest { run_id } => {
            export_verified_gate(context, prompt, run_id, ui_mode)?;
            Ok(SuggestedActionOutcome::ReopenPicker)
        }
        SuggestedActionExecution::SubmitGateDecision { run_id } => {
            let Some((receipt, root)) = accept_verified_gate(context, prompt, run_id, ui_mode)?
            else {
                return Ok(SuggestedActionOutcome::ReopenPicker);
            };
            prompt.present_paged_text("Signed decision receipt", &receipt)?;
            if let Some(root) = root {
                let result = reentry_runner_action_for_run(context, &root).and_then(|action| {
                    spawn_detached_action_and_attach(context, prompt, action, ui_mode)
                });
                match result {
                    Ok(outcome) => Ok(outcome),
                    Err(error) => {
                        prompt.present_paged_text(
                            "Decision accepted; re-entry failed",
                            &format!("{error:#}"),
                        )?;
                        Ok(SuggestedActionOutcome::ReopenPicker)
                    }
                }
            } else {
                Ok(SuggestedActionOutcome::ReopenPicker)
            }
        }
        SuggestedActionExecution::Exit => Ok(SuggestedActionOutcome::Completed(false)),
        SuggestedActionExecution::Run { run_id } => spawn_detached_action_and_attach(
            context,
            prompt,
            crate::runner::RunnerAction::Run {
                run_id: run_id.clone(),
                trusted_execution: false,
                local_only: false,
            },
            ui_mode,
        ),
        SuggestedActionExecution::Approve {
            run_id,
            gate_id,
            reason,
            ..
        } => {
            let gate_result = context.record_gate_decision_with_input(
                run_id,
                gate_id.as_deref(),
                transist::GateDecision::Approved,
                transist::GateDecisionInput {
                    reason: reason.clone(),
                    ..action
                        .review
                        .as_ref()
                        .map(|review| review.input())
                        .unwrap_or_default()
                },
            )?;
            if let Some(warning) = &gate_result.lease_release_warning {
                eprintln!(
                    "warning: gate decision committed with a lease release warning: {}",
                    warning.message
                );
            }
            let root_run_id = gate_result.root_run_id;
            let runner_action = reentry_runner_action_for_run(context, &root_run_id)?;
            spawn_detached_action_and_attach(context, prompt, runner_action, ui_mode)
        }
        SuggestedActionExecution::Reject {
            run_id,
            gate_id,
            reason,
            ..
        } => {
            let gate_result = context.record_gate_decision_with_input(
                run_id,
                gate_id.as_deref(),
                transist::GateDecision::Rejected,
                transist::GateDecisionInput {
                    reason: reason.clone(),
                    ..action
                        .review
                        .as_ref()
                        .map(|review| review.input())
                        .unwrap_or_default()
                },
            )?;
            if let Some(warning) = &gate_result.lease_release_warning {
                eprintln!(
                    "warning: gate decision committed with a lease release warning: {}",
                    warning.message
                );
            }
            let root_run_id = gate_result.root_run_id;
            let runner_action = reentry_runner_action_for_run(context, &root_run_id)?;
            spawn_detached_action_and_attach(context, prompt, runner_action, ui_mode)
        }
        SuggestedActionExecution::RequestChanges {
            run_id,
            gate_id,
            reason,
            ..
        } => {
            let gate_result = context.record_gate_decision_with_input(
                run_id,
                gate_id.as_deref(),
                transist::GateDecision::RequestChanges,
                transist::GateDecisionInput {
                    reason: reason.clone(),
                    ..action
                        .review
                        .as_ref()
                        .map(|review| review.input())
                        .unwrap_or_default()
                },
            )?;
            if let Some(warning) = &gate_result.lease_release_warning {
                eprintln!(
                    "warning: gate decision committed with a lease release warning: {}",
                    warning.message
                );
            }
            let root_run_id = gate_result.root_run_id;
            let runner_action = reentry_runner_action_for_run(context, &root_run_id)?;
            spawn_detached_action_and_attach(context, prompt, runner_action, ui_mode)
        }
        SuggestedActionExecution::RunsResume { run_id } => spawn_detached_action_and_attach(
            context,
            prompt,
            crate::runner::RunnerAction::Resume {
                run_id: run_id.clone(),
                trusted_execution: false,
                local_only: false,
            },
            ui_mode,
        ),
        SuggestedActionExecution::RunsCleanup { run_id } => spawn_detached_action_and_attach(
            context,
            prompt,
            crate::runner::RunnerAction::Cleanup {
                run_id: run_id.clone(),
                trusted_execution: false,
                local_only: false,
            },
            ui_mode,
        ),
        SuggestedActionExecution::CancelRun { run_id } => {
            let _ = (interrupt_flag, allow_interactive_picker);
            let cancellation = crate::execution::request_active_run_cancellation(context, run_id)?;
            let immediate_kill_note = cancellation
                .active_execution_cancellation_error
                .as_deref()
                .map(|error| format!(" Direct cancellation attempt did not complete: {error}"))
                .unwrap_or_default();
            prompt.present_paged_text(
                &format!("Cancellation requested: {}", run_id),
                &format!(
                    "Cancellation requested for root run tree {}.{}",
                    cancellation.root_run_id, immediate_kill_note
                ),
            )?;
            Ok(SuggestedActionOutcome::ReopenPicker)
        }
        SuggestedActionExecution::RunsShow { run_id } => load_then_present_json(
            prompt,
            "Loading run details",
            format!("Run details: {}", run_id),
            {
                let context = context.clone();
                let run_id = run_id.clone();
                move || context.runs_show(&run_id).map(Value::from)
            },
        ),
        SuggestedActionExecution::RunsShowFailed { run_id } => load_then_present_json(
            prompt,
            "Loading failed run details",
            format!("Run details (failed only): {}", run_id),
            {
                let context = context.clone();
                let run_id = run_id.clone();
                move || {
                    context
                        .runs_show(&run_id)
                        .map(Value::from)
                        .map(|run| filter_runs_show_steps(run, RunsShowStepFilter::Failed))
                }
            },
        ),
        SuggestedActionExecution::RunsPreflight { run_id } => load_then_present_json(
            prompt,
            "Running preflight",
            format!("Run preflight: {}", run_id),
            {
                let context = context.clone();
                let run_id = run_id.clone();
                move || context.runs_preflight(&run_id)
            },
        ),
        SuggestedActionExecution::RunsCapabilities { run_id } => {
            load_then_present_text(prompt, "Loading capability remediation", {
                let context = context.clone();
                let run_id = run_id.clone();
                move || {
                    let report = context.run_capabilities(&run_id)?;
                    Ok((
                        format!("Run capabilities: {}", run_id),
                        yaml_serde::to_string(&report.policy)?,
                    ))
                }
            })
        }
        SuggestedActionExecution::ViewFullDiagnostic { .. } => {
            anyhow::bail!("View full diagnostic is only available in the fullscreen TUI")
        }
        SuggestedActionExecution::RunsTail { run_id, limit } => load_then_present_json(
            prompt,
            "Loading run events",
            format!("Run events: {} (limit {})", run_id, limit),
            {
                let context = context.clone();
                let run_id = run_id.clone();
                let limit = *limit;
                move || context.runs_tail(&run_id, limit)
            },
        ),
        SuggestedActionExecution::InspectFailedStepDetails { run_id, step_id } => {
            load_then_present_text(prompt, "Loading failed step details", {
                let context = context.clone();
                let run_id = run_id.clone();
                let step_id = step_id.clone();
                move || build_failed_step_details_page(&context, &run_id, &step_id)
            })
        }
        SuggestedActionExecution::InspectFailedStepEvents {
            run_id,
            step_id,
            limit,
        } => load_then_present_text(prompt, "Loading failed step events", {
            let context = context.clone();
            let run_id = run_id.clone();
            let step_id = step_id.clone();
            let limit = *limit;
            move || build_failed_step_events_page(&context, &run_id, &step_id, limit)
        }),
        SuggestedActionExecution::InspectFailedStepStderr {
            run_id,
            step_id,
            artifact_relative_path,
        } => load_then_present_text(prompt, "Loading failed step stderr", {
            let context = context.clone();
            let run_id = run_id.clone();
            let step_id = step_id.clone();
            let artifact_relative_path = artifact_relative_path.clone();
            move || {
                build_failed_step_stderr_page(&context, &run_id, &step_id, &artifact_relative_path)
            }
        }),
        SuggestedActionExecution::InspectCleanupResult { run_id } => {
            load_then_present_text(prompt, "Loading cleanup result", {
                let context = context.clone();
                let run_id = run_id.clone();
                move || build_cleanup_result_page(&context, &run_id)
            })
        }
        SuggestedActionExecution::RunsReplay { run_id } => {
            // Auto-generate a fresh replay run-ref. Operators wanting a custom
            // run-ref drop to `transist runs replay <id> <ref>` from the CLI.
            let replay_run_id = uuid::Uuid::new_v4().to_string();
            spawn_detached_action_and_attach(
                context,
                prompt,
                crate::runner::RunnerAction::Replay {
                    source_run_id: run_id.clone(),
                    replay_run_id: replay_run_id.clone(),
                    trusted_execution: false,
                    local_only: false,
                },
                ui_mode,
            )
        }
        SuggestedActionExecution::LeaseInspect { run_id } => {
            load_then_present_text(prompt, "Loading lease details", {
                let context = context.clone();
                let run_id = run_id.clone();
                move || {
                    let body = match context.runs_lease_inspect(&run_id)? {
                        Some(record) => to_string_pretty(&record)?,
                        None => "(no active lease for this run tree)".to_string(),
                    };
                    Ok((format!("Lease inspect: {}", run_id), body))
                }
            })
        }
        SuggestedActionExecution::LeaseBreak { run_id } => {
            let _ = (interrupt_flag, allow_interactive_picker);
            // Picker variant never forces a live owner; require the CLI's
            // explicit `--force-live-owner` flag for that escalation.
            let lease = context.runs_lease_break(run_id, false)?;
            let body = match lease {
                Some(record) => format!(
                    "Removed lease for {}\n\n{}",
                    record.root_run_id,
                    to_string_pretty(&record)?
                ),
                None => "(no lease file present)".to_string(),
            };
            prompt.present_paged_text(&format!("Lease break: {}", run_id), &body)?;
            Ok(SuggestedActionOutcome::ReopenPicker)
        }
    }
}
