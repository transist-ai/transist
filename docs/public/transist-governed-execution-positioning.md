# Transist: Governed Execution for AI and Automation Workflows

**Predictable execution for AI-powered automation.**

Transist is an open-source runtime that governs explicit workflows. You
define how AI can influence actions on real systems.
Transist enforces permissions on the machine that runs the workflow.

Consider a governed incident workflow. A model reviews error logs and
recommends restarting the search service.

- **Path:** A condition in the workflow sends the recommendation for review.
  Only the declared restart step can call the service manager.
- **Authority:** That step requires both permission under local policy and
  sign-off from an authorized reviewer. Approval grants no new permissions.
- **Recovery:** If the request times out, inspect the run evidence and check
  when the service last started before deciding whether to retry.

## The Execution Boundary

The workflow is the unit of execution. It is an authored, reviewable process
that may combine deterministic logic, local or remote models, human approvals,
APIs, files, hardware, scripts, and existing software.

AI is optional. Model responses and tool results can vary. Predictability
comes from defined workflow paths, permission checks and recovery rules.

```text
Governed execution
  -> verify signed workflow and plugin packages
  -> prepare the run and check local permissions
  -> follow declared steps and enforce required approvals
  -> record results for inspection and recovery
```

The runtime remains deliberately narrow. Provider integrations, model behavior,
planning heuristics, and domain-specific operations belong in workflows,
plugins, adapters, or host integrations rather than in the kernel.

## What Distinguishes Transist

### Run close to the work

The runtime needs no hosted service. A workflow can run offline when all
required tools, data and other dependencies are available locally. It can
also call remote services when local policy permits the declared access and
those services are reachable.

### Keep workflows explicit

You can review, version, test and sign a workflow before it runs. The
workflow declares the steps, their inputs and outputs, and the conditions
for moving between steps. Transist saves this plan as an immutable **recipe**
and runs from that snapshot.

### Verify trust; do not create it at runtime

Trust creation and trust enforcement are separate. `transist-admin` creates
signing keys and detached signatures on an administrative system. The
`transist` runtime imports public trust roots, verifies signed workflow and
plugin artifacts, records trust decisions, and fails closed when governed
execution requirements are not satisfied.

The runtime does not generate private keys or sign executable artifacts.
Verifying a package signature grants no permission to use a tool or resource.

### Derive and constrain authority

The workflow declares the actions and resources it needs. Transist uses the
saved recipe and pinned plugin metadata to build capability requests. In
governed mode, it checks those requests against local policy before and
during execution.

Current capability requests cover adapters, pinned plugins and actions,
provider locality, logical secrets, filesystem resources, network origins, and
approvals. Resource confinement remains platform- and adapter-dependent and is
documented in the [security](security/threat-model.md) and
[policy](reference/runtime-modes.md) references.

### Treat external output as untrusted input

Model responses, plugin results, API responses, hardware signals, and human
decisions are inputs. A workflow can use them to choose between declared
paths. They cannot add steps, rewrite the recipe or expand permissions.

### Preserve inspectable history and evidence

Operators can inspect the saved recipe, inputs, state transitions, execution
records, reported artifacts, approvals and failures. This evidence supports
inspection and recovery. It is not a tamper-proof record of everything that
happened on the host or in an external system.

The runtime must keep resolved secrets out of its state, events, artifacts,
evidence, metrics and inspection exports. External tools can still disclose
data outside the runtime's view. Transist does not provide data loss prevention.

### Recover explicitly

Inspect the failed step and check for effects that already happened.
Retry continues an eligible failed run and preserves earlier attempts.
Replay starts a new run from the saved recipe and inputs, linked to the
original. Neither operation undoes external changes or guarantees they happen
only once.

## What the Current Runtime Enforces

Transist is a pre-1.0 public beta. [Governed mode](reference/runtime-modes.md)
is the default. It requires trusted packages and an explicit allowlist.

Standalone mode is for local evaluation. It starts with a permissive policy
and allows unsigned packages by default.

The current runtime provides:

- immutable run-scoped recipe snapshots;
- signed workflow and plugin verification in governed execution;
- normalized capability requests checked against local allowlist policy;
- version-pinned plugin actions and content-immutable plugin installation;
- filesystem and network policy enforced through platform-specific adapter
  boundaries;
- optional `--local-only` dispatch denial for actions declared as external,
  with applicable local network access capped at loopback;
- persisted state, execution history, artifacts, evidence, provenance, and
  gate decisions;
- inspection through the CLI, a local read-only companion server, and
  Prometheus metrics;
- explicit retry, resume, replay, cancellation, and cleanup operations.

Manual feedback can include a self-reported reviewer name. A sign-off gate in
governed mode requires a signed decision from an authorized reviewer.
Standalone mode records a skip and continues without approval.

Automated quality, security, policy, and cost-threshold gates are workflow or
extension patterns, not built-in gate types.

Provider locality depends on plugin declarations. Sandboxes differ by
platform, and usage is recorded only when an adapter or plugin reports it.
See [Known Limitations](reference/known-limitations.md) for the exact boundaries.

## Local Execution and Shared Visibility

Local runtime state remains authoritative for execution and recovery. The
companion server exposes read-only inspection and metrics for one runtime home.
You can collect these records in a shared dashboard. The dashboard does
not replace local state or control execution.

## Deployment Patterns

- On a server, an incident workflow can collect diagnostics and request
  sign-off before calling a service manager.
- On a workstation, you can review a generated patch before a declared step
  applies it.
- At the edge, a workflow with only local dependencies can process scanner
  input and query a database offline.

## Open by Design

Transist executes inside the user's trust boundary, so its execution logic and
security behavior must remain inspectable. Users should be able to audit,
build, test, and embed the runtime independently.

A useful installation does not require a Transist cloud account, permanent
vendor connection, bundled model runtime, container platform, or external
database for basic operation. Extensions can be developed and published
against public workflow, plugin, adapter, and protocol interfaces without being
added to the protected kernel.

Open source and upstream governance are separate concerns. The license permits
use, inspection, modification, and redistribution under its terms. The official
upstream remains maintainer-controlled so changes to execution and trust
contracts receive deliberate review.

## What Transist Is Not

Transist is not:

- a generic AI assistant or autonomous-agent framework;
- a model inference engine;
- a firmware updater or OTA delivery platform;
- a generic device-management system;
- a container orchestrator;
- a replacement for the tools, hardware, services, or systems a workflow
  invokes;
- a mandatory hosted control plane.

## When to Use Transist

Use Transist when you need to:

- let a model recommend an action without giving it permission to perform it;
- require sign-off before a workflow changes a live system;
- inspect what ran and what failed before deciding whether to retry.

## Positioning

AI can be unpredictable. The process that acts on its decisions should be predictable, controlled and inspectable.

## Where to Go Next

- **[See how permissions work](guides/trust/trusted-execution-walkthrough.md)**.
  Run a signed workflow and plugin in governed mode with an explicit grant
  for one workspace.
- **[Try a local workflow](guides/getting-started/quickstart.md)**.
  Generate a report in a temporary standalone home with a permissive policy.
  This quickstart requires no package signature verification or explicit grants.

For more detail:

- [Overview](overview.md) for the current runtime model
- [Runtime Modes](reference/runtime-modes.md) to compare governed and standalone modes
- [Compatibility and Stability](reference/compatibility-and-stability.md) for
  pre-1.0 guarantees
- [Threat Model](security/threat-model.md) for security boundaries
- [Known Limitations](reference/known-limitations.md) for current constraints
