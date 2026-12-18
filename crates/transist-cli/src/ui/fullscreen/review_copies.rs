// SPDX-License-Identifier: MPL-2.0
//! Private, read-only copies of pinned review documents for the local TUI.

use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use transist::{InspectionDocument, InspectionQueryPort, InspectionRunDetail};

#[derive(Debug)]
pub(super) struct ReviewFile {
    pub(super) member: Option<String>,
    pub(super) path: PathBuf,
}

#[derive(Debug)]
pub(super) struct ReviewCopy {
    _directory: tempfile::TempDir,
    pub(super) files: Vec<ReviewFile>,
}

/// Maps inspector-generated content links to local copies of the same revision.
pub(super) type ReviewCopies = BTreeMap<String, Arc<ReviewCopy>>;

#[derive(Default)]
pub(super) struct ReviewCopyCache(Mutex<ReviewCopies>);

impl ReviewCopyCache {
    /// Prepares copies off the UI thread and reuses them on refresh. The
    /// displayed view keeps copies alive even if its background loader exits.
    pub(super) fn prepare<'a>(
        &self,
        inspection: &impl InspectionQueryPort,
        runs: impl IntoIterator<Item = &'a InspectionRunDetail>,
    ) -> ReviewCopies {
        let mut prepared = ReviewCopies::new();
        let mut cache = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for run in runs {
            let run_id = &run.summary.run_id;
            for gate in &run.blocked_gates {
                let Ok(documents) = gate.review_documents() else {
                    continue;
                };
                for document in documents {
                    let link = document.links.content.clone();
                    if let Some(copy) = cache.get(&link) {
                        prepared.insert(link, Arc::clone(copy));
                    } else if let Ok(copy) = copy_revision(inspection, run_id, &document) {
                        let copy = Arc::new(copy);
                        cache.insert(link.clone(), Arc::clone(&copy));
                        prepared.insert(link, copy);
                    }
                }
            }
        }
        // Drop copies that no longer belong to a visible blocked gate.
        cache.retain(|link, _| prepared.contains_key(link));
        prepared
    }
}

fn copy_revision(
    inspection: &impl InspectionQueryPort,
    run_id: &str,
    requested: &InspectionDocument,
) -> Result<ReviewCopy> {
    let revision_id = &requested.revision.revision_id;
    let document = inspection
        .get_document(run_id, revision_id)?
        .context("missing revision")?;
    ensure!(
        document.revision == requested.revision,
        "review revision changed"
    );

    let directory = tempfile::Builder::new()
        .prefix("transist-review-")
        .tempdir()?;
    let root = directory.path().canonicalize()?;
    let read = |member: Option<&str>| {
        inspection
            .read_document_content(run_id, revision_id, member)?
            .map(|content| content.bytes)
            .context("missing review content")
    };
    // File revisions count as one file and have no tree members.
    // Empty folder revisions have neither members nor a file to copy.
    let files = if document.members.is_empty() && document.revision.file_count == 1 {
        vec![write_copy(&root, None, &read(None)?, 0)?]
    } else {
        document
            .members
            .into_iter()
            .enumerate()
            .map(|(index, member)| {
                let bytes = read(Some(&member.member_id))?;
                write_copy(&root, Some(member.relative_path), &bytes, index)
            })
            .collect::<Result<Vec<_>>>()?
    };
    Ok(ReviewCopy {
        _directory: directory,
        files,
    })
}

fn write_copy(
    root: &Path,
    member: Option<String>,
    bytes: &[u8],
    index: usize,
) -> Result<ReviewFile> {
    use std::io::Write;
    // Use generated names; an authored member path is only a display label.
    let path = root.join(format!("review-{index}"));
    let mut file = std::fs::File::create_new(&path)?;
    file.write_all(bytes)?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)?;
    Ok(ReviewFile { member, path })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_copy_is_absolute_read_only_and_preserves_exact_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let bytes = b"review bytes\n";
        let copy = write_copy(&root, Some("dir/exact.md".into()), bytes, 0).unwrap();
        assert!(copy.path.is_absolute());
        assert_eq!(copy.path.parent(), Some(root.as_path()));
        assert_eq!(copy.member.as_deref(), Some("dir/exact.md"));
        assert_eq!(std::fs::read(&copy.path).unwrap(), bytes);
        assert!(
            std::fs::metadata(copy.path)
                .unwrap()
                .permissions()
                .readonly()
        );
    }

    #[test]
    fn prepares_the_waiting_reviews_committed_file_once() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let home = root.join("home");
        std::fs::create_dir(&workspace).unwrap();
        transist::init_home_dir_with_mode(&home, transist::RuntimeOperatingMode::Standalone)
            .unwrap();
        let context = transist::TransistContext::with_home(&workspace, &home);
        let workflow = root.join("review.yaml");
        std::fs::write(&workflow, format!(
            "schema: transist.flow.v1\nid: local_review\nversion: v1\nworkspace: {{path: '{}', access: read_only}}\ndocuments:\n  draft: {{kind: file, max_bytes: 4096, initial: review-text}}\nsteps:\n  - id: review\n    control: control.gate.manual\n    with: {{review_documents: [draft]}}\n",
            workspace.display(),
        )).unwrap();
        context.compile_flow_file(&workflow).unwrap();
        context
            .prepare_workflow("local_review@v1", Some("run"), Default::default())
            .unwrap();
        assert_eq!(context.run_started_run("run").unwrap().status, "blocked");

        let inspection = context.inspection();
        let detail = inspection.get_run("run").unwrap().unwrap();
        let cache = ReviewCopyCache::default();
        let first = cache.prepare(&inspection, [&detail]);
        let second = cache.prepare(&inspection, [&detail]);
        assert_eq!(first.len(), 1);
        let copy = first.values().next().unwrap();
        assert!(Arc::ptr_eq(copy, second.values().next().unwrap()));
        let file = copy.files[0].path.clone();
        assert_eq!(std::fs::read(&file).unwrap(), b"review-text");

        let link = first.keys().next().unwrap();
        let rows = super::super::run_detail::wrapped_detail_lines_with_reviews(
            vec![format!("        Content: {link}")],
            vec![None],
            32,
            Some(&first),
        );
        assert!(rows.len() > 1, "long local paths wrap");
        assert!(rows.iter().all(|row| row.openable.as_ref() == Some(&file)));
        assert!(!rows.iter().any(|row| row.text.contains("/api/")));

        drop(first);
        drop(second);
        drop(cache);
        assert!(!file.exists());
    }
}
