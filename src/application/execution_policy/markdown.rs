// SPDX-License-Identifier: MPL-2.0
//! Operator-facing rendering of execution-policy reports.

use super::*;
use crate::application::runs::markdown_value;
use serde::Serialize;
use std::fmt::Write as _;

fn code(value: &str) -> String {
    format!("`{}`", markdown_value(value))
}

fn optional(value: Option<&str>) -> String {
    value.map_or_else(|| "unknown".into(), code)
}

fn label(value: impl Serialize) -> String {
    let value = serde_json::to_value(value).expect("policy enum serializes");
    code(value.as_str().expect("policy enum serializes as a string"))
}

fn optional_label(value: Option<impl Serialize>) -> String {
    value.map_or_else(|| "unknown".into(), label)
}

fn list(values: impl IntoIterator<Item = String>) -> String {
    let values: Vec<_> = values.into_iter().collect();
    if values.is_empty() {
        "empty".into()
    } else {
        values.join(", ")
    }
}

fn strings(values: &[String]) -> String {
    list(values.iter().map(|value| code(value)))
}

impl ExecutionPolicyReport {
    /// Render every projected policy fact as escaped, readable Markdown.
    pub fn render_markdown(&self) -> String {
        let mut out = String::from("## Execution policy\n\n");
        match &self.view {
            ExecutionPolicyView::Prospective {
                workflow_ref,
                path_mode,
                evaluation_mode,
                run_created,
                validation_status,
                status,
                context,
                checks,
                steps,
            } => {
                let _ = writeln!(
                    out,
                    "Workflow: {} | Validation: {} | Status: {}\n",
                    code(workflow_ref),
                    label(validation_status),
                    code(status)
                );
                let _ = writeln!(
                    out,
                    "- Schema: {} | View: `prospective` | Paths: {} | Evaluation: {} | Run created: `{run_created}`",
                    code(&self.schema),
                    label(path_mode),
                    label(evaluation_mode)
                );
                render_context(&mut out, context);
                let _ = writeln!(out, "\n### Checks\n");
                if checks.is_empty() {
                    let _ = writeln!(out, "- Empty");
                }
                for check in checks {
                    let _ = writeln!(
                        out,
                        "- {}: {} (step: {})",
                        code(&check.code),
                        label(check.status),
                        optional(check.step_path.as_deref())
                    );
                }
                for phase in [StepPhase::Main, StepPhase::Cleanup] {
                    let phase_steps: Vec<_> = steps
                        .iter()
                        .filter(|step| step.step.phase == phase)
                        .collect();
                    if phase_steps.is_empty() {
                        continue;
                    }
                    let _ = writeln!(out, "\n### {} steps", phase_name(phase));
                    for step in phase_steps {
                        render_step(&mut out, &step.step);
                        let _ = writeln!(out, "\n**Current evaluation**");
                        render_evaluation(&mut out, &step.current);
                    }
                }
                if steps.is_empty() {
                    let _ = writeln!(out, "\n### Steps\n\n- Empty");
                }
            }
            ExecutionPolicyView::Historical {
                run_id,
                path_mode,
                completeness,
                gaps,
                runs,
            } => {
                let _ = writeln!(
                    out,
                    "Selected run: {} | Completeness: {}\n",
                    code(run_id),
                    label(completeness)
                );
                let _ = writeln!(
                    out,
                    "- Schema: {} | View: `historical` | Paths: {}",
                    code(&self.schema),
                    label(path_mode)
                );
                let _ = writeln!(out, "\n### Evidence gaps\n");
                if gaps.is_empty() {
                    let _ = writeln!(out, "- Empty");
                }
                for gap in gaps {
                    let execution = gap
                        .execution
                        .map_or_else(|| "unknown".into(), |n| format!("`{n}`"));
                    let _ = writeln!(
                        out,
                        "- Run {}, step {}, execution {execution}: {} ({})",
                        code(&gap.run_id),
                        optional(gap.step_id.as_deref()),
                        code(&gap.code),
                        code(&gap.source)
                    );
                }
                if runs.is_empty() {
                    let _ = writeln!(out, "\n### Runs\n\n- Empty");
                }
                for run in runs {
                    let _ = writeln!(
                        out,
                        "\n### Run {}\n\n- Parent: {} | Workflow: {}",
                        code(&run.run_id),
                        optional(run.parent_run_id.as_deref()),
                        optional(run.workflow_ref.as_deref())
                    );
                    render_context(&mut out, &run.context);
                    if run.steps.is_empty() {
                        let _ = writeln!(out, "\n- Steps: empty");
                    }
                    for phase in [StepPhase::Main, StepPhase::Cleanup] {
                        let phase_steps: Vec<_> = run
                            .steps
                            .iter()
                            .filter(|step| step.step.phase == phase)
                            .collect();
                        if phase_steps.is_empty() {
                            continue;
                        }
                        let _ = writeln!(out, "\n#### {} steps", phase_name(phase));
                        for step in phase_steps {
                            render_step(&mut out, &step.step);
                            if step.attempts.is_empty() {
                                let _ = writeln!(out, "- Attempts: empty");
                            }
                            for attempt in &step.attempts {
                                let _ = writeln!(
                                    out,
                                    "\n**Attempt {} — status {}**",
                                    attempt.execution,
                                    code(&attempt.status)
                                );
                                render_evaluation(&mut out, &attempt.evaluation);
                                render_managed(&mut out, attempt.managed_egress.as_ref());
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

fn phase_name(phase: StepPhase) -> &'static str {
    match phase {
        StepPhase::Main => "Main",
        StepPhase::Cleanup => "Cleanup",
    }
}

fn render_context(out: &mut String, context: &PolicyContext) {
    let _ = writeln!(out, "\n**Context**");
    let _ = writeln!(
        out,
        "- Runtime mode: {} | Policy profile: {} | Capability enforcement: {}",
        optional(context.runtime_mode.as_deref()),
        optional(context.policy_profile.as_deref()),
        optional(context.capability_enforcement.as_deref())
    );
    let _ = writeln!(
        out,
        "- Trusted execution: {} | Trust decision: {} | Local only: {}",
        optional(context.trusted_execution_mode.as_deref()),
        optional(context.trust_decision.as_deref()),
        context
            .local_only_mode
            .map_or_else(|| "unknown".into(), |v| format!("`{v}`"))
    );
    let _ = writeln!(
        out,
        "- Transfer recording: {} | Recording mode: {}",
        optional(context.transfer_recording.as_deref()),
        optional(context.recording_mode.as_deref())
    );
}

fn render_step(out: &mut String, step: &PolicyStep) {
    let _ = writeln!(
        out,
        "\n##### Step {} ({})",
        code(&step.step_path),
        label(step.phase)
    );
    let _ = writeln!(
        out,
        "- Adapter: {} | Plugin: {} | Version: {} | Action: {}",
        optional(step.adapter.as_deref()),
        optional(step.plugin_id.as_deref()),
        optional(step.plugin_version.as_deref()),
        optional(step.action.as_deref())
    );
    let _ = writeln!(out, "\n**Requested policy**");
    render_overrides(out, "Workflow", &step.requested.workflow);
    render_overrides(out, "Step", &step.requested.step);
    match &step.requested.workspace {
        None => {
            let _ = writeln!(out, "- Workspace: unknown");
        }
        Some(workspace) => {
            let _ = writeln!(
                out,
                "- Workspace: path {}, access {}",
                optional(workspace.path.as_deref()),
                optional_label(workspace.access)
            );
        }
    }
    render_pair(out, "Resolved policy", &step.resolved);
}

fn render_overrides(out: &mut String, name: &str, overrides: &PolicyOverrides) {
    match &overrides.network {
        Some(policy) => render_network(out, &format!("{name} network"), None, policy),
        None => {
            let _ = writeln!(out, "- {name} network: undeclared");
        }
    }
    match &overrides.filesystem {
        Some(policy) => render_filesystem(out, &format!("{name} filesystem"), None, policy),
        None => {
            let _ = writeln!(out, "- {name} filesystem: undeclared");
        }
    }
}

fn render_pair(out: &mut String, name: &str, pair: &PolicyPair) {
    let _ = writeln!(out, "\n**{name}**");
    match &pair.network {
        Some(network) => render_network(
            out,
            "Network",
            Some(network.source.as_deref()),
            &network.policy,
        ),
        None => {
            let _ = writeln!(out, "- Network: unknown");
        }
    }
    match &pair.filesystem {
        Some(filesystem) => render_filesystem(
            out,
            "Filesystem",
            Some(filesystem.source.as_deref()),
            &filesystem.policy,
        ),
        None => {
            let _ = writeln!(out, "- Filesystem: unknown");
        }
    }
}

fn render_network(
    out: &mut String,
    name: &str,
    source: Option<Option<&str>>,
    policy: &NetworkProjection,
) {
    let source = source.map_or_else(String::new, |value| format!("; source {}", optional(value)));
    let hosts = list(
        policy
            .allow_hosts
            .iter()
            .map(|host| optional(host.as_deref())),
    );
    let ports = list(policy.allow_ports.iter().map(|port| format!("`{port}`")));
    let _ = writeln!(
        out,
        "- {name}: mode {}{source}; hosts {hosts}; ports {ports}; TLS required `{}`; max redirects `{}`",
        label(policy.mode),
        policy.tls_required,
        policy.max_redirects
    );
}

fn render_filesystem(
    out: &mut String,
    name: &str,
    source: Option<Option<&str>>,
    policy: &FilesystemProjection,
) {
    let source = source.map_or_else(String::new, |value| format!("; source {}", optional(value)));
    let _ = writeln!(
        out,
        "- {name}: workspace access {}{source}; workspace root {}; read paths {}; write paths {}",
        optional_label(policy.workspace_access),
        optional(policy.workspace_root.as_deref()),
        strings(&policy.read_allow_paths),
        strings(&policy.write_allow_paths)
    );
}

fn render_evaluation(out: &mut String, evaluation: &PolicyEvaluation) {
    let _ = writeln!(
        out,
        "- Provider: {} | Denial reason: {}",
        optional(evaluation.provider_kind.as_deref()),
        optional(evaluation.denial_reason.as_deref())
    );
    render_pair(out, "Effective policy", &evaluation.effective);
    let _ = writeln!(out, "- Changes: {}", strings(&evaluation.changes));
    if evaluation.grants.is_empty() {
        let _ = writeln!(out, "- Grants: empty");
    }
    for grant in &evaluation.grants {
        let _ = writeln!(
            out,
            "- Grant: {} | Resource: {} | Operations: {} | Coverage: {}",
            code(&grant.capability),
            optional(grant.resource.as_deref()),
            strings(&grant.operations),
            label(grant.coverage)
        );
    }
    match &evaluation.support {
        None => {
            let _ = writeln!(out, "- Support: unknown");
        }
        Some(support) => {
            let _ = writeln!(
                out,
                "- Support: OS {}; arch {}; filesystem boundary {}; network boundary {}; managed egress available {}; limits {}",
                optional(support.os.as_deref()),
                optional(support.arch.as_deref()),
                optional(support.filesystem_workspace_boundary.as_deref()),
                optional(support.network_egress_boundary.as_deref()),
                support
                    .managed_egress_available
                    .map_or_else(|| "unknown".into(), |v| format!("`{v}`")),
                strings(&support.limits)
            );
        }
    }
}

fn render_managed(out: &mut String, managed: Option<&ManagedEgressProjection>) {
    let Some(managed) = managed else {
        let _ = writeln!(out, "- Managed egress: unknown");
        return;
    };
    let _ = writeln!(
        out,
        "- Managed egress backend: {}",
        optional_label(managed.backend)
    );
    match &managed.connected_by_pair {
        None => {
            let _ = writeln!(out, "- Connections by pair: unknown");
        }
        Some(pairs) if pairs.is_empty() => {
            let _ = writeln!(out, "- Connections by pair: empty");
        }
        Some(pairs) => {
            for pair in pairs {
                let _ = writeln!(
                    out,
                    "- Connected: {} port `{}`; connections `{}`",
                    code(&pair.host),
                    pair.port,
                    pair.connections
                );
            }
        }
    }
    match &managed.denials {
        None => {
            let _ = writeln!(out, "- Denials: unknown");
        }
        Some(denials) => {
            let _ = writeln!(
                out,
                "- Denials: authority `{}`; hello `{}`; address `{}`; limit `{}`",
                denials.authority, denials.hello, denials.address, denials.limit
            );
        }
    }
    match &managed.diagnostics {
        None => {
            let _ = writeln!(out, "- Broker diagnostics: unknown");
        }
        Some(diagnostics) => {
            let _ = writeln!(
                out,
                "- Broker diagnostics: malformed `{}`; authentication `{}`; not allowlisted `{}`; omitted `{}`; transport errors `{}`",
                diagnostics.malformed,
                diagnostics.authentication,
                diagnostics.not_allowlisted,
                diagnostics.omitted,
                diagnostics.transport_errors
            );
            if diagnostics.denied_by_pair.is_empty() {
                let _ = writeln!(out, "- Denied pairs: empty");
            }
            for pair in &diagnostics.denied_by_pair {
                let _ = writeln!(
                    out,
                    "- Denied: {} port `{}`; count `{}`",
                    code(&pair.host),
                    pair.port,
                    pair.count
                );
            }
            if diagnostics.limits.is_empty() {
                let _ = writeln!(out, "- Broker limits: empty");
            }
            for (limit, count) in &diagnostics.limits {
                let _ = writeln!(out, "- Broker limit: {}; count `{count}`", label(limit));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn policy_step(path: &str, phase: &str) -> Value {
        json!({
            "step_path": path, "phase": phase, "adapter": "http",
            "plugin_id": "plugin", "plugin_version": "v1", "action": "fetch",
            "requested": {
                "workflow": {"network": {
                    "mode": "allowlist", "allow_hosts": ["api.example.com", null],
                    "allow_ports": [443], "tls_required": true, "max_redirects": 0
                }},
                "step": {},
                "workspace": {"path": "/work/`<unsafe>&", "access": "read_only"}
            },
            "resolved": {
                "network": {"source":"workflow", "mode":"loopback", "allow_hosts":[],
                    "allow_ports":[], "tls_required":false, "max_redirects":0},
                "filesystem": {"source":"step", "workspace_access":"read_only",
                    "workspace_root":"/work", "read_allow_paths":["/external"],
                    "write_allow_paths":[]}
            }
        })
    }

    fn evaluation() -> Value {
        json!({
            "provider_kind":"local", "effective":{"network":null,"filesystem":null},
            "changes":["local_only_ceiling"],
            "grants":[{"capability":"filesystem", "resource":"/work/`<unsafe>&",
                "operations":["read"], "coverage":"granted"}],
            "support":{"os":"macos", "arch":"aarch64",
                "filesystem_workspace_boundary":"supported", "network_egress_boundary":"not_evaluated",
                "managed_egress_available":false, "limits":["same_user_read"]},
            "denial_reason":null
        })
    }

    fn context() -> Value {
        json!({"runtime_mode":"standalone", "policy_profile":null, "capability_enforcement":null,
            "trusted_execution_mode":null, "trust_decision":null, "local_only_mode":false,
            "transfer_recording":null, "recording_mode":null})
    }

    fn report(value: Value) -> ExecutionPolicyReport {
        serde_json::from_value(value).unwrap()
    }

    fn assert_no_blank_items(text: &str) {
        assert!(!text.lines().any(|line| line.trim() == "-"), "{text}");
    }

    #[test]
    fn execution_policy_markdown_prospective_order_and_policy_values() {
        let mut step = policy_step("invoke", "main");
        step["current"] = evaluation();
        let report = report(json!({
            "schema": EXECUTION_POLICY_SCHEMA, "view":"prospective",
            "workflow_ref":"demo@v1", "path_mode":"exact", "evaluation_mode":"validation",
            "run_created":false, "validation_status":"failed", "status":"blocked",
            "context": context(),
            "checks":[{"step_path":"invoke", "code":"capability_not_granted", "status":"failed"}],
            "steps":[step]
        }));
        let text = report.render_markdown();
        assert!(text.contains("Workflow: `demo@v1` | Validation: `failed` | Status: `blocked`"));
        assert!(text.find("### Main steps").unwrap() < text.find("##### Step `invoke`").unwrap());
        assert!(
            text.find("##### Step `invoke`").unwrap() < text.find("Workflow network:").unwrap()
        );
        assert!(text.contains("- `capability_not_granted`: `failed` (step: `invoke`)"));
        assert!(text.contains("mode `allowlist`; hosts `api.example.com`, unknown; ports `443`; TLS required `true`; max redirects `0`"));
        assert!(text.contains("Step network: undeclared"));
        assert!(text.contains("read paths `/external`; write paths empty"));
        assert!(text.contains("Network: unknown"));
        assert!(text.contains("- Grant: `filesystem` | Resource: `/work/&#96;&lt;unsafe&gt;&amp;` | Operations: `read` | Coverage: `granted`"));
        assert!(text.contains("managed egress available `false`; limits `same_user_read`"));
        assert_no_blank_items(&text);
    }

    #[test]
    fn execution_policy_markdown_history_orders_attempts_and_broker_facts() {
        let mut step = policy_step("clean", "cleanup");
        let mut attempt = evaluation();
        attempt["execution"] = json!(2);
        attempt["status"] = json!("failed");
        attempt["managed_egress"] = json!({
            "backend":"bwrap",
            "connected_by_pair":[{"host":"api.example.com","port":443,"connections":0}],
            "denials":{"authority":1,"hello":2,"address":3,"limit":4},
            "diagnostics":{"malformed":1,"authentication":0,"not_allowlisted":1,
                "denied_by_pair":[{"host":"other.example.com","port":8443,"count":1}],
                "omitted":0,"transport_errors":2,"limits":{"capacity":4}}
        });
        step["attempts"] = json!([attempt]);
        let report = report(json!({
            "schema":EXECUTION_POLICY_SCHEMA, "view":"historical", "run_id":"root",
            "path_mode":"exact", "completeness":"partial",
            "gaps":[{"run_id":"child","step_id":"clean","execution":2,"source":"request","code":"missing"}],
            "runs":[{"run_id":"child","parent_run_id":"root","workflow_ref":"demo@v1",
                "context":context(),"steps":[step]}]
        }));
        let text = report.render_markdown();
        let run = text.find("### Run `child`").unwrap();
        let phase = text.find("#### Cleanup steps").unwrap();
        let step = text.find("##### Step `clean`").unwrap();
        let attempt = text.find("**Attempt 2 — status `failed`**").unwrap();
        let provider = text.find("- Provider: `local`").unwrap();
        assert!(run < phase && phase < step && step < attempt && attempt < provider);
        assert!(text.contains("- Connected: `api.example.com` port `443`; connections `0`"));
        assert!(text.contains("- Denials: authority `1`; hello `2`; address `3`; limit `4`"));
        assert!(text.contains("- Denied: `other.example.com` port `8443`; count `1`"));
        assert!(text.contains("- Broker limit: `capacity`; count `4`"));
        assert!(text.contains("Run `child`, step `clean`, execution `2`: `missing` (`request`)"));
        assert_no_blank_items(&text);
    }
}
