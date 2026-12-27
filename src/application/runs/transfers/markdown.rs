// SPDX-License-Identifier: MPL-2.0
//! Shared Markdown for the transfer section in show and evidence export.

use super::RunTreeTransferSummary;
use serde::Serialize;
use std::fmt::Write as _;

impl RunTreeTransferSummary {
    /// Renders the recorded transfer counts and gaps as Markdown.
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "## Run-tree external transfers\n");
        let _ = writeln!(out, "- Selected run: `{}`", markdown_value(&self.run_id));
        let _ = writeln!(
            out,
            "- Recorded dispatches: **{} direct, {} descendant, {} total**",
            self.direct_count, self.descendant_count, self.total_count
        );
        let _ = writeln!(out, "- Completeness: `{}`", label(self.completeness));
        let _ = writeln!(
            out,
            "- Completeness applies to the records checked. A dispatch record does not prove delivery, bytes sent, or absence of other traffic."
        );
        let _ = writeln!(out, "\n### Recording by run\n");
        for run in &self.runs {
            let _ = writeln!(
                out,
                "- Run `{}`, parent `{}`: recording `{}`, {} recorded",
                markdown_value(&run.run_id),
                markdown_value(run.parent_run_id.as_deref().unwrap_or("none")),
                label(run.recording_mode),
                run.recorded_count
            );
        }
        let _ = writeln!(out, "\n### Dispatches\n");
        if self.dispatches.is_empty() {
            let _ = writeln!(out, "- None recorded");
        }
        for dispatch in &self.dispatches {
            let _ = writeln!(
                out,
                "- Run `{}`, step `{}`, execution {}: plugin `{}`, action `{}`, evidence `{}`",
                markdown_value(&dispatch.run_id),
                markdown_value(&dispatch.step_id),
                dispatch.execution,
                markdown_value(dispatch.plugin_id.as_deref().unwrap_or("unknown")),
                markdown_value(dispatch.action.as_deref().unwrap_or("unknown")),
                markdown_value(&dispatch.evidence_path)
            );
        }
        let _ = writeln!(out, "\n### Evidence gaps\n");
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
            let _ = writeln!(out, ": `{}` (`{}`)", label(gap.code), label(gap.source));
        }
        out
    }
}

pub(super) fn label(value: impl Serialize) -> String {
    serde_json::to_string(&value)
        .expect("transfer report enums serialize as strings")
        .trim_matches('"')
        .to_string()
}

/// Makes one persisted value safe inside a Markdown code span.
pub(in crate::application::runs) fn markdown_value(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '`' => escaped.push_str("&#96;"),
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            character if character.is_control() => escaped.push(' '),
            character => escaped.push(character),
        }
    }
    escaped
}
