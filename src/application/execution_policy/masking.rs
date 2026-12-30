// SPDX-License-Identifier: MPL-2.0
//! Report-local path aliases for evidence exports.

use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
struct Paths {
    aliases: BTreeMap<String, String>,
    workspaces: usize,
    externals: usize,
}

impl Paths {
    fn mask(&mut self, value: &mut String, workspace: bool) {
        let key = value
            .strip_prefix("workspace://")
            .or_else(|| value.strip_prefix("file://"))
            .unwrap_or(value)
            .to_owned();
        let alias = self.aliases.entry(key).or_insert_with(|| {
            let (kind, count) = if workspace {
                ("workspace", &mut self.workspaces)
            } else {
                ("external", &mut self.externals)
            };
            *count += 1;
            format!("{kind}-{count}")
        });
        *value = alias.clone();
    }

    fn filesystem(&mut self, fs: &mut FilesystemProjection) {
        if let Some(root) = &mut fs.workspace_root {
            self.mask(root, true);
        }
        for path in fs
            .read_allow_paths
            .iter_mut()
            .chain(&mut fs.write_allow_paths)
        {
            self.mask(path, false);
        }
    }

    fn pair(&mut self, pair: &mut PolicyPair) {
        if let Some(fs) = &mut pair.filesystem {
            self.filesystem(&mut fs.policy);
        }
    }

    fn step(&mut self, step: &mut PolicyStep) {
        for overrides in [&mut step.requested.workflow, &mut step.requested.step] {
            if let Some(fs) = &mut overrides.filesystem {
                self.filesystem(fs);
            }
        }
        if let Some(path) = step
            .requested
            .workspace
            .as_mut()
            .and_then(|ws| ws.path.as_mut())
        {
            self.mask(path, true);
        }
        self.pair(&mut step.resolved);
    }

    fn evaluation(&mut self, evaluation: &mut PolicyEvaluation) {
        self.pair(&mut evaluation.effective);
        for grant in &mut evaluation.grants {
            if grant.capability != "filesystem" {
                continue;
            }
            if let Some(resource) = &mut grant.resource {
                let prefix = if resource.starts_with("workspace://") {
                    "workspace://"
                } else if resource.starts_with("file://") {
                    "file://"
                } else {
                    continue;
                };
                let mut path = resource.clone();
                self.mask(&mut path, prefix == "workspace://");
                *resource = format!("{prefix}{path}");
            }
        }
    }
}

impl ExecutionPolicyReport {
    /// Mask the historical builder's sorted report before serialization or rendering.
    pub(crate) fn masked_for_export(mut self) -> Self {
        let mut paths = Paths::default();
        if let ExecutionPolicyView::Historical {
            path_mode, runs, ..
        } = &mut self.view
        {
            *path_mode = PathMode::Masked;
            for run in runs {
                for step in &mut run.steps {
                    paths.step(&mut step.step);
                    for attempt in &mut step.attempts {
                        paths.evaluation(&mut attempt.evaluation);
                    }
                }
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execution_policy_export_masks_typed_paths_and_preserves_aliases() {
        let fs = FilesystemProjection {
            workspace_access: None,
            read_allow_paths: vec![
                "~/secret`<path>".into(),
                "/home/user/secret`<path>".into(),
                "/external/two".into(),
            ],
            write_allow_paths: vec!["~/secret`<path>".into()],
            workspace_root: None,
        };
        let step = PolicyStep {
            step_path: "invoke".into(),
            phase: StepPhase::Main,
            adapter: None,
            plugin_id: None,
            plugin_version: None,
            action: None,
            requested: RequestedPolicy {
                workflow: PolicyOverrides {
                    filesystem: Some(fs.clone()),
                    network: None,
                },
                workspace: Some(WorkspaceDeclaration {
                    path: Some("/workspace/private".into()),
                    access: None,
                }),
                ..Default::default()
            },
            resolved: PolicyPair {
                filesystem: Some(SourcedFilesystem {
                    source: None,
                    policy: fs.clone(),
                }),
                network: None,
            },
        };
        let grants = [
            "file://~/secret`<path>",
            "workspace:///workspace/private",
            "run://artifacts",
            "run://evidence",
        ]
        .into_iter()
        .map(|resource| PolicyGrant {
            capability: "filesystem".into(),
            resource: Some(resource.into()),
            operations: vec!["read".into()],
            coverage: GrantCoverage::Granted,
        })
        .collect();
        let report = ExecutionPolicyReport::new(ExecutionPolicyView::Historical {
            run_id: "root".into(),
            path_mode: PathMode::Exact,
            completeness: Completeness::Complete,
            gaps: vec![],
            runs: vec![HistoricalRun {
                run_id: "root".into(),
                parent_run_id: None,
                workflow_ref: None,
                context: PolicyContext::default(),
                steps: vec![HistoricalStep {
                    step,
                    attempts: vec![PolicyAttempt {
                        execution: 1,
                        status: "success".into(),
                        evaluation: PolicyEvaluation {
                            effective: PolicyPair {
                                filesystem: Some(SourcedFilesystem {
                                    source: None,
                                    policy: FilesystemProjection {
                                        workspace_root: Some("/workspace/private".into()),
                                        ..fs
                                    },
                                }),
                                network: None,
                            },
                            grants,
                            ..Default::default()
                        },
                        managed_egress: None,
                    }],
                }],
            }],
        });
        let masked = report.clone().masked_for_export();
        assert_eq!(masked, report.clone().masked_for_export());
        let json = serde_json::to_string(&masked).unwrap();
        let markdown = masked.render_markdown();
        for raw in ["~/secret", "/external/two", "/workspace/private", "`<path>"] {
            assert!(!json.contains(raw), "{raw}");
            assert!(!markdown.contains(raw), "{raw}");
        }
        for expected in [
            "external-1",
            "external-2",
            "external-3",
            "workspace-1",
            "file://external-1",
            "workspace://workspace-1",
            "run://artifacts",
            "run://evidence",
        ] {
            assert!(json.contains(expected), "{expected}");
            assert!(markdown.contains(expected), "{expected}");
        }
        assert!(
            serde_json::to_string(&report)
                .unwrap()
                .contains("/workspace/private")
        );
    }
}
