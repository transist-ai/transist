# Transist

**Governed execution for AI and automation at the edge.**

Transist is an open-source runtime for explicit, inspectable, and recoverable
workflows on devices, machines, and edge infrastructure.

Combine scripts, APIs, existing tools, and human decisions in one workflow.
Add AI models where they help. Define what may run, limit what it may access,
and keep evidence of what happened.

Execution, policy enforcement, inspection, and recovery stay local. No hosted
service is required.

[Download a published release](https://github.com/transist-ai/transist/releases/latest) ·
[Run your first workflow](#getting-started) ·
[Explore more examples](#explore-more-examples) ·
[Documentation](docs/public/overview.md) · [Vision](VISION.md)

[![Mainline Validation](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml)
[![Security Scan](https://github.com/transist-ai/transist/actions/workflows/security.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/security.yml)
[![Release](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml/badge.svg)](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml)
[![MSRV](https://img.shields.io/badge/MSRV-1.88.0-blue?logo=rust)](rust-toolchain.toml)
[![Docs](https://img.shields.io/badge/docs-transist.ai-blue)](https://transist.ai/docs)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL%202.0-blue.svg)](LICENSE)

## Getting Started

Start with two short workflows: run a local report, then pause a run for human
approval. For recovery, reusable steps, or AI-assisted diagnostics, jump to
[more examples](#explore-more-examples).

### Installation and verification

[Download Transist 0.3.0](https://github.com/transist-ai/transist/releases/tag/v0.3.0)
for your [Linux or macOS platform][platforms]. [Verify the archive][verification]
with the committed `transist-release.minisign.pub` before extracting it.
For another version, use the guides from its release tag.

Both demos need Python 3. On Linux, install bubblewrap, enable user namespaces,
and keep `transist-sandbox-launcher` beside `transist`. See
[Installation and Local Setup][installation] for platform-specific instructions.

### Run your first workflow

Watch Transist generate a report on your machine, with no account, API key,
or network connection. Open a terminal in the extracted archive and create a
separate home for this demo:

```bash
export PATH="$PWD/bin:$PATH"
export TRANSIST_HOME="$(mktemp -d "$HOME/transist-demo.XXXXXX")"
transist home init --mode standalone --home "$TRANSIST_HOME"
```

Install the bundled shell plugin and report workflow. Review the installation
plan, press `q` if it opens in a pager, then confirm when prompted:

```bash
transist plugins install --path plugins/shell/plugin.yaml
transist workflows install --path examples/quickstart/quickstart.workflow.yaml
```

Start the workflow and watch its steps in your terminal:

```bash
transist workflows run quickstart.demo@0.1.0 --input subject=hello --ui tui
```

When `write_report` finishes, the report and run history are saved in the demo
home. Quit the viewer and use `transist runs list` in the same terminal to see
your run. The [Standalone Quickstart][standalone-guide] shows how to inspect
the report.

### Pause a workflow for approval

The [manual approval workflow](workflows/demos/getting_started/08_manual_gate/workflow.yaml)
prints a message, waits for your decision, then prints a second message only
if you approve. Try it from the same terminal and archive directory:

```bash
transist workflows install --path workflows/demos/getting_started/08_manual_gate/workflow.yaml
```

Confirm the installation, then run it with the archive directory as its
read-only workspace:

```bash
transist workflows run demo_08_manual_gate@0.1.0 --input "repo_path=$PWD" --ui tui
```

When the run pauses at `review-gate`, choose **Approve** in the viewer and
confirm. Watch `post_gate` run. If you choose **Reject** instead, the workflow
stops before that step.

## Explore more examples

The [bundled demos](workflows/demos/getting_started/README.md) run locally with
the same shell plugin. Pick a workflow by what you want to try:

- [Recover a failed run](workflows/demos/getting_started/03_resume_after_failure/README.md):
  fix the cause, retry the failed step, and inspect both attempts under the same run ID.
- [Repeat a step until a condition is met](workflows/demos/getting_started/06_loop_until_condition/README.md):
  watch a counter reach three and the loop stop.
- [Call a reusable module](workflows/demos/getting_started/07_subflow_basics/README.md):
  pass a topic to a greeting module, then read the file it produces in the parent workflow.

### Simulated device

Explore a simulated device with the [Device guide][device-guide] and
[Device plugin][device-plugin]. Try [health][device-health],
[diagnostics][device-diagnostics], [approval][device-approval],
[recovery][device-recovery], and [evidence][device-evidence].

![Terminal recording of device recovery: approve a restart, restore the probe, and retry the same run](docs/public/assets/device-recovery.gif)

Follow the [text walkthrough][device-guide] to try the recovery yourself.

For examples that use models and external tools, see the companion catalogs:

- **Workflow examples:** Browse the separate [transist-workflows](https://github.com/transist-ai/transist-workflows) catalog (repository access required).
  *Edge fault advisory* lets you review diagnostics before sending them to a model.
  *Hotfix ticket delivery* takes a Jira issue through implementation and GitHub pull request review.
- **Plugin examples:** Browse the separate [transist-plugins](https://github.com/transist-ai/transist-plugins) catalog for integrations through the formal `adapter + plugin + action` interface.

## Why Transist?

Running a tool locally puts it close to your data. You still need to decide
what it may do and how to recover if it stops halfway through a task.

| Property | What Transist 0.3.0 provides in governed mode |
| --- | --- |
| Signed workloads | Verify workflow and plugin signatures against trusted public keys. |
| Bounded authority | Check declared capabilities against local policy before acting. |
| Execution evidence | Inspect decisions, run history, artifacts, and recovery state. |
| Offline governance | Apply local controls while disconnected if all required resources are available locally. |
| Data sovereignty | Use `--local-only` to reject declared external providers and restrict applicable network access to loopback. |

Isolation depends on the adapter and platform. `--local-only` is not a firewall,
and an empty transfer log cannot prove that no data left the machine. See the
[Threat Model](docs/public/security/threat-model.md) and [Known Limitations][limitations].

## How it works

### Governed execution

In governed mode, a workflow follows this path:

```text
Authored workflow and plugins
            ↓
Verify package signatures at installation
            ↓
Prepare the run and check local permissions
            ↓
Execute declared steps → tools, APIs, models, or human decisions
            ↓
Inspect recorded results and decide how to recover
```

Use `transist-admin` on an administrative machine to create keys and sign
packages. The runtime imports public trust roots and verifies signatures.
Installing a trusted package grants no permissions and starts no run.

Transist resolves dependencies and stores a **recipe**, the execution plan
for the run. Before calling a tool through `adapter + plugin + action`, the
runtime checks the requested capabilities against local policy.

Transist orchestrates steps deterministically, but external results can vary.
Before you retry, resume, or replay a run, check for effects that already
happened. Recovery cannot undo them or guarantee they happen only once.

Follow the [governed walkthrough][trusted-walkthrough] to try the report
example offline. In a fresh governed home, import the demo public trust
root, install the signed workflow and plugin, and grant access to one workspace.
The signatures establish trust in the packages; the workspace grant controls
where they may write. The walkthrough also covers cancellation, retry, and
evidence export.

### What can a workflow access?

In governed mode, workflows declare what they need. Local policy controls
which requests the runtime allows.

| Capability | What you control |
| --- | --- |
| Workflows | Which workflow versions may run. |
| Plugins | Which actions a workflow may call on each pinned plugin version. |
| Filesystem | Which workspace a workflow may use and whether it is read-only or writable. |
| Network | Which destinations a step may reach, subject to [adapter and platform support](docs/public/reference/network-policy.md). |
| Secrets | Which credentials the runtime may deliver to a step. |
| Approvals | Who can sign which decisions for a workflow version and gate. |

A grant to call an action does not grant access to the credentials it needs.
See [Secrets and Runtime Policy in Practice](docs/public/guides/trust/secrets-and-runtime-policy-in-practice.md).

### Who can approve the next step?

A trusted workflow may still need a reviewer's decision. In the governed
[sign-off demo][manual-gates], the workflow pauses at `publish-review` before
printing a message. An operator exports the request. A reviewer signs a
decision on a separate machine, where the private key stays.

Transist verifies the signature and checks the reviewer's current grant for
this workflow version, gate, and outcome. Without a matching grant, the run
stays blocked. An authorized approval lets the workflow continue; an authorized
rejection stops it. Neither grants the workflow new permissions.

Verify the receipt offline to see what the reviewer's key signed. Check the
run history to see whether the next step actually ran.

- **Routine feedback** (`control.gate.manual`) records approval, rejection, or
  a request for changes. A reviewer name is optional and self-reported.
- **Sign-off** (`control.gate.signoff`) requires a signed decision in
  governed mode. Standalone records a skip and continues. A skip produces no
  decision receipt and cannot count as approval.

### What if an approved script changes?

Suppose you approve an AI-generated SQL script that keeps **90 days** of
audit logs. Before it runs, a model produces a new revision that keeps only
**9 days**.

If the workflow stores the script as a managed document and requires
[review of the exact revision](docs/public/handbook/03-inspection-and-recovery/03-manual-gates.md#review-exact-document-revisions),
Transist blocks the database step until the new revision is approved. The
database step still needs a separate grant to receive production credentials.
The run history shows which revision you approved and whether the step ran.

## Where to go next

- **Extend Transist:** Read the [Workflow Schema](docs/public/reference/workflow-schema.md),
  [Plugin Manifest](docs/public/reference/plugin-manifest.md), and
  [Workflow Patterns Cookbook](docs/public/guides/authoring/workflow-patterns-cookbook.md).
- **Optional AI-assisted authoring:** The archive and checkout contain the
  complete tracked `.agents/skills/` tree as ancillary authoring guidance, not
  a runtime, API, or schema contract. See
  [AI-Assisted Authoring With Repo Skills](docs/public/guides/authoring/ai-assisted-authoring-with-repo-skills.md).
- **Operate and inspect:** See the [Handbook](docs/public/handbook/README.md),
  [CLI Reference](docs/public/reference/cli.md), and
  [Companion Server Guide](docs/public/guides/inspection/companion-http-server-in-practice.md).
- **Understand the design:** See [Architecture](ARCHITECTURE.md),
  [Kernel Contract](docs/developer/architecture/kernel-contract.md), and
   [Roadmap](ROADMAP.md).

## Release status and compatibility

Transist 0.3.0 is a public beta. Versioned public interfaces are protected
within a minor line. Minor releases may introduce documented breaking changes
until `1.0.0`. Bundled workflows and plugins still use version `0.1.0`.

The supported distribution is the signed binary archive, not a public Rust
library. The archive has its own distribution README. To build from source,
use the full checkout and Rust `1.88.0`; see
[Build From Source](ARCHITECTURE.md#build-from-source).

Keep the old home and matching binary for unfinished runs that need the old
contract. See the [0.3.0 release notes][release-notes] and
[Compatibility and Stability][compatibility] for upgrade and recovery guidance.

## License & Support

Transist is licensed under [MPL-2.0](LICENSE). See [Support](SUPPORT.md) for
help, [Contributing](CONTRIBUTING.md) to participate, and
[Security](SECURITY.md) for private vulnerability reporting. See also the
[Maintainers](MAINTAINERS.md) and [Code of Conduct](CODE_OF_CONDUCT.md).

[trusted-walkthrough]: docs/public/guides/trust/trusted-execution-walkthrough.md
[standalone-guide]: docs/public/guides/getting-started/quickstart.md
[verification]: docs/public/reference/release-artifact-verification.md
[platforms]: docs/public/reference/supported-platforms.md
[installation]: docs/public/guides/getting-started/installation-and-local-setup.md
[manual-gates]: docs/public/handbook/03-inspection-and-recovery/03-manual-gates.md#offline-review-on-two-machines
[release-notes]: docs/public/releases/0.3.0.md
[compatibility]: docs/public/reference/compatibility-and-stability.md
[limitations]: docs/public/reference/known-limitations.md
[device-guide]: https://github.com/transist-ai/transist-workflows/blob/main/docs/device-showcase.md
[device-plugin]: https://github.com/transist-ai/transist-plugins/blob/main/plugins/device/README.md
[device-health]: https://github.com/transist-ai/transist-workflows/blob/main/examples/device_health/README.md
[device-diagnostics]: https://github.com/transist-ai/transist-workflows/blob/main/examples/device_diagnostics/README.md
[device-approval]: https://github.com/transist-ai/transist-workflows/blob/main/examples/device_approval/README.md
[device-recovery]: https://github.com/transist-ai/transist-workflows/blob/main/examples/device_recovery/README.md
[device-evidence]: https://github.com/transist-ai/transist-workflows/blob/main/examples/device_evidence/README.md
