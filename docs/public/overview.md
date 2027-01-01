# Transist: Governed Execution for AI and Tool Workflows

Transist is an open-source runtime that governs explicit workflows. You
define the steps, the tools they can call and where human review is required.
If you use AI, you choose which decisions a model can influence.

## Why Governed Execution?

You can review which steps may act on a model's recommendation before the
workflow runs. Predictable execution means the allowed paths, permission
checks and recovery rules are explicit. Model responses and tool results
can vary.

Transist defaults to [governed mode](./reference/runtime-modes.md). It
verifies workflow and plugin signatures and separately checks each step's
permissions against local policy. Standalone mode is for local evaluation
and allows unsigned packages with a permissive policy by default.

## What Sets Transist Apart

### 1. The workflow is data, not code

You can review, version and sign a workflow before running it. When Transist
prepares a run, it saves an immutable execution plan called a **recipe**.
The runtime follows that recipe even if the source file changes.

### 2. The runtime verifies trust; it never creates it

Use `transist-admin` on an administrative machine to create keys and sign
packages. The runtime imports public trust roots, verifies signatures and
records trust decisions. A trusted signature grants no permissions.

### 3. Plugins are content-immutable; runs pin their assets

Transist rejects changed plugin files under the same installed version.
Before resuming or replaying a run, it checks the saved plugin and asset
digests. Snapshot-backed runs use private copies of prompts and shell
`source://` files, so they can continue without the original source directory.

### 4. The LLM is an untrusted participant

Model outputs and plugin results are inputs to the workflow. A condition can
use a result to select a declared branch. The result cannot add steps, change
the recipe or grant access to more resources.

### 5. Determinism is a contract

The kernel follows defined rules for state transitions, retries and recovery.
It keeps an append-only execution history and tracks available artifacts
and evidence by attempt. A retry can produce a different result.

### 6. Limit access to external services

`--local-only` blocks steps that declare an external provider and limits
applicable network access to loopback. Isolation depends on the adapter and
platform. An empty transfer record does not prove that no data left the
machine. See [Known Limitations](./reference/known-limitations.md).

### 7. The kernel is small on purpose

The kernel controls workflow execution and recovery. External work goes
through the versioned `adapter + plugin + action` interface. Provider
integrations and model behavior stay outside the kernel.

## Core Foundations

### Local-First Execution

Local state is authoritative for execution and recovery. No hosted service
is required. A workflow can run offline when all its dependencies are
available locally.

### Evidence Over Trust

Inspect the recorded decisions, step results and available artifacts to
understand what the runtime observed. These records are not tamper-proof
and may not show whether an external action took effect.

### Inspection & Recovery

Check the failed step and the affected system before retrying. Retry continues
an eligible failed run. Replay starts a new run from the saved recipe and
inputs. Neither undoes changes already made by an external tool.

### Shared Visibility

The read-only companion server exposes run details and Prometheus metrics.
You can collect these records without taking control of local runs.

### Explicit Control Boundaries

Manual feedback can include a self-reported reviewer name. For signed
approval, use a sign-off gate in governed mode. Transist verifies the
reviewer's signature and checks that the reviewer can approve this gate.

Approval lets the workflow continue without granting new permissions.
Standalone mode skips sign-off and records the skip, which does not count
as approval.

## Get Started

- **[See how permissions work](./guides/trust/trusted-execution-walkthrough.md)**.
  Run a signed workflow and plugin in governed mode with an explicit grant
  for one workspace.
- **[Try a local workflow](./guides/getting-started/quickstart.md)**.
  Generate a report in a temporary standalone home with a permissive policy.
  This quickstart requires no package signature verification or explicit grants.

For more detail:

- **[Governed Runtime Setup and Delivery](./guides/trust/governed-runtime-setup-and-delivery.md)**: Set up regular controlled plugin and workflow delivery.
- **[Runtime Modes](./reference/runtime-modes.md)**: Compare governed and standalone modes.
- **[Handbook](./handbook/README.md)**: Learn the mental model, runtime behavior, and extension boundaries.
- **[Workflow Schema](./reference/workflow-schema.md)**: Details of authoring `transist.flow.v1` files.
