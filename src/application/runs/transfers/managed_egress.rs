// SPDX-License-Identifier: MPL-2.0
//! Broker evidence for the same selected subtree as the transfer report.

use super::markdown::{label, markdown_value};
use super::{RunTreeEvidence, TransferGapCode};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use transist_core::ports::{
    ManagedBackend, ManagedDenials, ManagedDiagnostics, ManagedEgressEvidence, ManagedPairCount,
};

/// Broker counts and evidence coverage for the selected run tree.
///
/// Verified aggregates above `u64::MAX` are capped and reported as a gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedEgressSummary {
    /// Selected run, which can be a contained run.
    pub run_id: String,
    /// Whether all expected broker counts are known.
    pub completeness: ManagedEgressCompleteness,
    /// Successful upstream TCP connections from verified complete attempts.
    pub verified_connections: u64,
    /// Full connection count, or null if coverage is partial.
    pub total_connections: Option<u64>,
    /// Verified counts sorted by host, then numeric port.
    pub connected_by_pair: Vec<ManagedPairCount>,
    /// Denials from verified complete attempts, by reason.
    pub denied_by_reason: ManagedDenials,
    /// Managed attempts sorted by run, step, and numeric execution.
    pub attempts: Vec<ManagedEgressAttempt>,
    /// Sorted, distinct evidence gaps.
    pub gaps: Vec<ManagedEgressGap>,
}

/// Completeness of the managed broker evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedEgressCompleteness {
    /// The selected tree and all expected broker counts were verified.
    Complete,
    /// At least one part of the tree or expected broker count is unknown.
    Partial,
}

/// Broker evidence for one managed attempt, including cleanup attempts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedEgressAttempt {
    /// Owning run.
    pub run_id: String,
    /// Owning step.
    pub step_id: String,
    /// One-based execution ordinal.
    pub execution: u32,
    /// Backend from validated evidence, if available.
    pub backend: Option<ManagedBackend>,
    /// Verified counts sorted by host and port, or null if unknown.
    pub connected_by_pair: Option<Vec<ManagedPairCount>>,
    /// Verified denial counts, or null if unknown.
    pub denied_by_reason: Option<ManagedDenials>,
    /// Only available for verified attempts from hosts recording detailed denials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<ManagedDiagnostics>,
}

/// A reason managed broker counts could not be established.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ManagedEgressGap {
    /// Affected run.
    pub run_id: String,
    /// Affected step, if known.
    pub step_id: Option<String>,
    /// Affected execution, if known.
    pub execution: Option<u32>,
    /// Record or relationship checked.
    pub source: String,
    /// Stable reason code.
    pub code: String,
}

impl ManagedEgressGap {
    fn new(
        run_id: &str,
        step_id: Option<&str>,
        execution: Option<u32>,
        source: &str,
        code: String,
    ) -> Self {
        Self {
            run_id: run_id.to_string(),
            step_id: step_id.map(str::to_string),
            execution,
            source: source.to_string(),
            code,
        }
    }
}

impl RunTreeEvidence {
    /// Summarizes managed attempts without using external-transfer recording flags.
    pub(in crate::application::runs) fn managed_egress_summary(
        &self,
    ) -> Option<ManagedEgressSummary> {
        let mut gaps = self
            .gaps
            .iter()
            .map(|gap| {
                ManagedEgressGap::new(
                    &gap.run_id,
                    gap.step_id.as_deref(),
                    gap.execution,
                    &label(gap.source),
                    label(gap.code),
                )
            })
            .collect::<BTreeSet<_>>();
        let mut attempts = BTreeMap::new();
        for (run_id, node) in &self.nodes {
            let Some(run) = &node.records else {
                continue;
            };
            let scan = run.scan_managed_egress();
            gaps.extend(scan.issues.iter().map(|issue| {
                let source = if run.recipe.is_err() {
                    "recipe"
                } else if run.issues.contains(issue) {
                    "execution"
                } else {
                    "broker"
                };
                ManagedEgressGap::new(
                    run_id,
                    issue.step_id.as_deref(),
                    issue.execution,
                    source,
                    label(TransferGapCode::from(issue.code)),
                )
            }));
            for attempt in scan.attempts {
                attempts.insert(
                    (run_id.clone(), attempt.step_id, attempt.execution),
                    attempt.evidence,
                );
            }
        }
        summarize(&self.run_id, attempts, gaps)
    }
}

fn summarize(
    run_id: &str,
    evidence: BTreeMap<(String, String, u32), Option<ManagedEgressEvidence>>,
    mut gaps: BTreeSet<ManagedEgressGap>,
) -> Option<ManagedEgressSummary> {
    if evidence.is_empty() && gaps.is_empty() {
        return None;
    }

    let mut connections = BTreeMap::<_, u64>::new();
    let mut denials = ManagedDenials::default();
    let mut overflow = false;
    let mut add = |count: &mut u64, value: u64| match count.checked_add(value) {
        Some(sum) => *count = sum,
        None => {
            *count = u64::MAX;
            overflow = true;
        }
    };
    let mut attempts = Vec::new();
    for ((run_id, step_id, execution), evidence) in evidence {
        let mut attempt = ManagedEgressAttempt {
            run_id,
            step_id,
            execution,
            backend: evidence.as_ref().map(|evidence| evidence.backend),
            connected_by_pair: None,
            denied_by_reason: None,
            diagnostics: None,
        };
        match evidence {
            Some(mut evidence) if evidence.complete => {
                evidence
                    .connected_by_pair
                    .sort_by(|left, right| (&left.host, left.port).cmp(&(&right.host, right.port)));
                for pair in &evidence.connected_by_pair {
                    add(
                        connections
                            .entry((pair.host.clone(), pair.port))
                            .or_default(),
                        pair.connections,
                    );
                }
                let counts = evidence.denied_by_reason;
                add(&mut denials.authority, counts.authority);
                add(&mut denials.hello, counts.hello);
                add(&mut denials.address, counts.address);
                add(&mut denials.limit, counts.limit);
                attempt.connected_by_pair = Some(evidence.connected_by_pair);
                attempt.denied_by_reason = Some(counts);
                attempt.diagnostics = evidence.diagnostics;
            }
            evidence => {
                let code = if evidence.is_some() {
                    Some("incomplete")
                } else if gaps.iter().any(|gap| {
                    gap.run_id == attempt.run_id
                        && gap.step_id.as_deref() == Some(attempt.step_id.as_str())
                        && gap.execution == Some(execution)
                }) {
                    None
                } else {
                    Some("missing_record")
                };
                if let Some(code) = code {
                    gaps.insert(ManagedEgressGap::new(
                        &attempt.run_id,
                        Some(&attempt.step_id),
                        Some(execution),
                        "broker",
                        code.to_string(),
                    ));
                }
            }
        }
        attempts.push(attempt);
    }
    let mut verified_connections = 0;
    let connected_by_pair = connections
        .into_iter()
        .map(|((host, port), connections)| {
            add(&mut verified_connections, connections);
            ManagedPairCount {
                host,
                port,
                connections,
            }
        })
        .collect();
    if overflow {
        gaps.insert(ManagedEgressGap::new(
            run_id,
            None,
            None,
            "broker",
            "count_overflow".to_string(),
        ));
    }
    let complete = gaps.is_empty();
    Some(ManagedEgressSummary {
        run_id: run_id.to_string(),
        completeness: if complete {
            ManagedEgressCompleteness::Complete
        } else {
            ManagedEgressCompleteness::Partial
        },
        verified_connections,
        total_connections: complete.then_some(verified_connections),
        connected_by_pair,
        denied_by_reason: denials,
        attempts,
        gaps: gaps.into_iter().collect(),
    })
}

impl ManagedEgressSummary {
    /// Renders broker counts, attempts, and evidence gaps as Markdown.
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "## Managed egress\n");
        let _ = writeln!(out, "- Selected run: `{}`", markdown_value(&self.run_id));
        let _ = writeln!(out, "- Completeness: `{}`", label(self.completeness));
        let _ = writeln!(
            out,
            "- Verified connections: **{}**",
            self.verified_connections
        );
        let total = self
            .total_connections
            .map_or_else(|| "unknown".to_string(), |n| n.to_string());
        let _ = writeln!(out, "- Total managed connections: **{total}**");
        let _ = writeln!(
            out,
            "- Counts cover broker-observed TCP connections. They do not prove delivery."
        );
        let _ = writeln!(out, "\n### Verified connections by pair\n");
        render_pairs(&mut out, &self.connected_by_pair);
        let _ = writeln!(out, "\n### Verified denials by reason\n");
        let _ = writeln!(out, "- {}", denial_counts(self.denied_by_reason));
        let _ = writeln!(out, "\n### Managed attempts\n");
        if self.attempts.is_empty() {
            let _ = writeln!(out, "- None recorded");
        }
        for attempt in &self.attempts {
            let backend = attempt.backend.map_or_else(|| "unknown".to_string(), label);
            let _ = write!(
                out,
                "- Run `{}`, step `{}`, execution {}: backend `{backend}`",
                markdown_value(&attempt.run_id),
                markdown_value(&attempt.step_id),
                attempt.execution,
            );
            if let (Some(pairs), Some(denials)) =
                (&attempt.connected_by_pair, attempt.denied_by_reason)
            {
                let connections: u128 = pairs.iter().map(|pair| u128::from(pair.connections)).sum();
                let _ = writeln!(
                    out,
                    ", connections={connections}, {}",
                    denial_counts(denials)
                );
                if let Some(details) = &attempt.diagnostics {
                    if denials.authority > 0 {
                        let _ = writeln!(
                            out,
                            "  - Malformed: {}, authentication failed: {}, not allowlisted: {}, omitted: {}",
                            details.malformed,
                            details.authentication,
                            details.not_allowlisted,
                            details.omitted
                        );
                    }
                    for pair in &details.denied_by_pair {
                        let _ = writeln!(
                            out,
                            "  - Not allowlisted: `{}:{}` ({} attempts)",
                            markdown_value(&pair.host),
                            pair.port,
                            pair.count
                        );
                    }
                    for (phase, count) in &details.limits {
                        let _ = writeln!(out, "  - Limit `{}`: {count}", label(*phase));
                    }
                    if details.transport_errors > 0 {
                        let _ = writeln!(
                            out,
                            "  - Connection I/O errors: {}",
                            details.transport_errors
                        );
                    }
                }
            } else {
                let _ = writeln!(out, ", connections=unknown, denials=unknown");
            }
        }
        let _ = writeln!(out, "\n### Managed egress evidence gaps\n");
        if self.gaps.is_empty() {
            let _ = writeln!(out, "- None found");
        }
        for gap in &self.gaps {
            let _ = write!(out, "- Run `{}`", markdown_value(&gap.run_id));
            if let Some(step_id) = &gap.step_id {
                let _ = write!(out, ", step `{}`", markdown_value(step_id));
            }
            if let Some(execution) = gap.execution {
                let _ = write!(out, ", execution {execution}");
            }
            let _ = writeln!(
                out,
                ": `{}` (`{}`)",
                markdown_value(&gap.code),
                markdown_value(&gap.source),
            );
        }
        out
    }
}

fn render_pairs(out: &mut String, pairs: &[ManagedPairCount]) {
    if pairs.is_empty() {
        let _ = writeln!(out, "- None recorded");
    }
    for pair in pairs {
        let _ = writeln!(
            out,
            "- `{}:{}`: {}",
            markdown_value(&pair.host),
            pair.port,
            pair.connections,
        );
    }
}

fn denial_counts(denials: ManagedDenials) -> String {
    format!(
        "authority: {}, hello: {}, address: {}, limit: {}",
        denials.authority, denials.hello, denials.address, denials.limit,
    )
}

#[cfg(test)]
#[path = "../../run_managed_egress_tests.rs"]
mod tests;
