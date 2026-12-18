# Feedback and Sign-off Gates

A **manual gate** is a first-class feature in Transist that brings human judgment into a workflow run. It is not just a pause; it is a recorded decision point.

## What happens when a run is "Blocked"?

When a workflow hits a `control.gate.manual` step, the runner stops and waits for a decision. This state is saved in the run record and is visible through the CLI and inspection UI.

## Recording a Decision

`control.gate.manual` is for direct feedback in every home mode. Use the
separate `control.gate.signoff` primitive for signed approval. In governed mode,
a signed decision requires the workflow's pinned `approval:decide` capability
and a current grant for the reviewer's key, workflow version, gate, and outcome.

In the fullscreen TUI, open the blocked run and select **Export review
request…**. Enter a new file path. The result shows the saved path and SHA-256
digest. Sign the request with `transist-admin` on the signing machine. Back in
the TUI, select **Submit signed decision…**, enter the signed file path, and
check the gate, decision, and reason before confirming. The receipt is shown
separately from the result of starting the runner.

### Offline review on two machines

The release archive includes
`workflows/demos/getting_started/12_signed_signoff/workflow.yaml`. It waits at
`publish-review` and then prints a message. The example uses no network or
managed documents. Use the `transist` and `transist-admin` binaries from the
same release on their respective machines.

On the signing machine, set `BUNDLE` to the absolute path of the extracted
release. From a separate private scratch directory, package the example and
create a separate reviewer key:

```bash
transist-admin key generate --name demo-publisher --private-key-file publisher.key
transist-admin key export-public --private-key-file publisher.key --trust-root-file publisher.pub
transist-admin workflow package \
  "$BUNDLE/workflows/demos/getting_started/12_signed_signoff/workflow.yaml" \
  --version 0.1.0 --private-key-file publisher.key --output "$PWD/signoff-demo-package"
transist-admin key generate --name release-reviewer --private-key-file reviewer.key
transist-admin key export-public --private-key-file reviewer.key --trust-root-file reviewer.pub
```

Transfer `signoff-demo-package`, `publisher.pub`, and `reviewer.pub` to a
scratch directory on the runtime machine. Keep both private keys on the signing
machine. Set `BUNDLE` to the absolute path of the extracted release on the
runtime machine. From the scratch directory, create a fresh governed home and
install the package and the shipped `shell` plugin:

```bash
export TRANSIST_HOME="$(mktemp -d)"
transist home init --mode governed --home "$TRANSIST_HOME"
transist trust import publisher.pub
transist trust import "$BUNDLE/examples/quickstart/trust/quickstart-demo.pub"
transist plugins install --path "$BUNDLE/plugins/shell/plugin.yaml" --trusted-execution
transist workflows install --package signoff-demo-package --approve
DEMO=demo_12_signed_signoff@0.1.0
WORKSPACE="$(mktemp -d)"
transist workflows authorize "$DEMO" --input "repo_path=$WORKSPACE"
transist workflows check "$DEMO" --input "repo_path=$WORKSPACE" --live --trusted-execution --local-only
```

`workflows authorize` grants the workflow its declared capabilities. It does
not grant the reviewer access. Register the reviewer and grant the exact
approval scope. Start the demo and use `runs status` to confirm that it is
blocked before exporting the request:

```bash
transist approvers register release-reviewer --display 'Release reviewer' --public-key reviewer.pub
transist approvers grant release-reviewer --workflow "$DEMO" --gate publish-review --decision approved
transist workflows run "$DEMO" --run-ref signoff-demo --input "repo_path=$WORKSPACE" \
  --trusted-execution --local-only --ui plain
transist runs status signoff-demo
transist runs gate request signoff-demo publish-review --output request.json
```

Read the SHA-256 from the trusted runtime console and transfer `request.json`
to the signing machine. If your own gate reviews a document, also transfer
the exact committed revision shown in the request. Verify the revision ID and
file digest, or the tree manifest and its members, against that request.

```bash
read -r REQUEST_DIGEST
transist-admin gate sign --request request.json --expected-sha256 "$REQUEST_DIGEST" \
  --private-key-file reviewer.key --decision approved --reason 'Reviewed the demo request' \
  --output signed.json
```

Paste the digest from the runtime console at `read`. Check the details shown by
the signer and type `sign` to confirm. Transfer `signed.json` to the runtime:

```bash
transist runs gate submit signed.json
transist runs status signoff-demo
```

The demo keeps its read-only workspace when you submit a signed decision from
another directory. The runtime reports receipt acceptance before it resumes
the run. Repeating the same submission returns the original receipt. If the run
did not resume,
inspect the run and use its recovery command. Use `rejected` to stop the run.
Approve and Reject each require their own exact grant.

To audit later, use the owning run and request ID shown by `submit`. For a
nested gate the owning run may be a child run. Transfer the exported receipt
to the signing machine before verifying it:

```bash
read -r REQUEST_ID  # Paste the request ID shown by submit.
transist runs gate evidence signoff-demo --request-id "$REQUEST_ID" --output receipt.json
# On the signing machine, with an independently retained public key:
transist-admin gate verify --evidence receipt.json --public-key reviewer.pub
```

The receipt remains verifiable after key removal. The signature proves control
of the key, not human presence or trusted signing time. Keep runtime state
protected by the local OS, and keep the private key off the runtime machine.

The runtime does not convert an old wait or reissue its request. Preserve the
old home and its matching binary. To adopt the new gate kinds, reinstall
reviewed definitions and start a fresh run in a compatible new home.

Standalone homes continue past sign-off and record **Skipped — standalone mode**.
A skipped gate has no decision or receipt and cannot satisfy a `reviewed_by`
binding.

### Direct feedback

Feedback gates accept three outcomes:

1. **`transist runs gate approve <run-id> --review-id <review-id>`**: The workflow proceeds to the next step.
2. **`transist runs gate reject <run-id> --review-id <review-id>`**: The workflow stops through the rejection path.
3. **`transist runs gate request-changes <run-id> --review-id <review-id> --reason "..."`**: The workflow records the requested changes, often inside a review loop.

For plain feedback, copy the suggested command from `transist runs status <run-id>`
or get the ID with `transist runs gate review-id <run-id>`. The gate ID names the
step; the review ID names one visit to that step. Keep the original ID when
retrying. The TUI supplies the displayed review ID automatically. Document-review
gates use `--review-request-id` instead of `--review-id`. Get it from the
suggested command or read it with the exact request using `runs gate review-request`.

For an older workflow without a declared workspace, submit the decision from
the directory where you started the run. If a decision from another directory
fails with an authority mismatch, return to the original directory and retry
with the same review ID.

Each decision creates a record in the run's `gates/` folder. Approve and Reject
allow an omitted reason. Request changes requires this decision's explicit
comment. Actor identity is optional and self-asserted. The runtime checks
`--actor`, then `TRANSIST_ACTOR`, then `manual_gates.actor` in `<home>/config.yaml`,
then `identity.actor` in user settings.

Gate decisions are stored under the **exact validated gate id**: every authored and persisted gate id must satisfy the identifier rule (ASCII alphanumerics plus `.`, `_`, and `-` after a mandatory alphanumeric first character). No lossy slug normalization is applied, so `review-a`, `review_a`, and `review.a` remain distinct gates. A decision record is only honored when its stored `run_id` and `gate_id` match the request; a mismatched record fails closed rather than being treated as a decision for a different run or gate.

The fullscreen TUI uses the same optional identity sources without prompting.
You can save an actor through Preferences → `Set/Unset gate actor`.

In the fullscreen TUI, **Approve**, **Reject**, and **Request changes** ask for
confirmation. **Reject** prompts for an optional comment first. Blank input
is treated as no comment. **Request changes** requires a nonblank comment.
In the plain terminal action picker, only **Approve** and **Request changes**
ask for confirmation, and only **Request changes** requires a comment.
Confirmation defaults to **No**. Approving or requesting changes resumes the
blocked run. Requesting changes may rerun preceding work. Rejecting fails the
gate and may trigger failure cleanup. **No** (or **Esc** in the TUI) returns to
the current screen or picker with the gate unchanged. Canceling the comment
prompt also stops before confirmation. Direct CLI commands do not ask for
this additional confirmation.

In the normal case, omit the gate ID and let Transist decide the currently blocked gate from the run lineage. Provide the gate ID only when you need the extra assertion.

## Why use Gates instead of just pausing?

In many systems, a "pause" is invisible. You don't know who approved it, why they approved it, or what they were looking at.

In Transist, a Gate provides **Accountability**:

- **Who:** History identifies the verified credential or labels the identity as self-asserted.
- **When:** The timestamp of the decision is saved.
- **Why:** Operators can provide a reason, such as "The PR description needs a security note."
- **What:** The run record points reviewers to the artifacts and evidence produced before the gate.

This turns a simple "approval step" into a sturdy, auditable piece of your operational history.

## Review history in central inspection

Open the owning run's Gates tab. Each review shows who decided, the outcome,
the comment if supplied, and when it was recorded. Expand Review evidence for
document revision metadata and signed decision details. Anonymous feedback,
self-reported actors, verified sign-offs and mode skips are distinct.
Manual pushes and automatic sync both include this history. Keep credentials
out of comments. The runtime sends the fingerprint, never the reviewer's key.

## Granting access to several sign-offs

For example, to let a reviewer approve every sign-off in one installed release,
including its nested modules, use:

```bash
transist approvers grant release-reviewer --workflow release@0.1.0 --all-signoffs --decision approved
```

This does not grant rejection or access to the next version. Use `--gate <id>`
to narrow the selection or `--all-decisions` to select both approval and rejection.
`revoke` accepts the same selectors. `changed_grants` lists only entries that changed.

## Other gate shapes

### Review exact document revisions

Use `with.review_documents: [notes]` on a manual gate, then
`{$document: notes, access: read, reviewed_by: review_step}` on its consumer.
`review_step` is the gate's step ID in the **same recipe**, not its optional
`gate_id`. Modules share root documents but require their own lexical gates.
The review surface shows names, byte/file counts, exact revision IDs/digests and
opaque content links. Decisions persist that request in history. Restarting while
waiting retains the same review content; a later revision blocks consumption until
another approval, including identical bytes in a different revision. No consumer
probe or invocation starts with a stale/missing/rejected approval. This binds only
managed documents, not arbitrary workspace mutations. See the
[authoring contract](../../reference/workflow-schema.md#document-review-gates).

Manual gates are implemented today. Automated, policy, quality, security, and cost-threshold gates are design directions or policy patterns unless a specific workflow implements them with current steps and plugins.

Examples include requiring tests before success, human review before opening a PR, or approval before an expensive model call. Document those as workflow patterns, not as built-in magic.

---

### Related

- [Inspecting Runs, Artifacts, Evidence, and Events Guide](../../guides/inspection/inspecting-runs-artifacts-evidence-and-events.md)
- [CLI Reference](../../reference/cli.md)
- [Workflow Schema Reference](../../reference/workflow-schema.md)

**Navigation:**

- Previous: [Artifacts, Evidence, and Events](02-artifacts-evidence-and-events.md)
- Next: [Resume and Replay](04-resume-and-replay.md)
