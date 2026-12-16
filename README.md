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
[Governed walkthrough][trusted-walkthrough] ·
[Documentation](docs/public/overview.md) · [Vision](VISION.md)

[![Mainline Validation](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml)
[![Security Scan](https://github.com/transist-ai/transist/actions/workflows/security.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/security.yml)
[![Release](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml/badge.svg)](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml)
[![MSRV](https://img.shields.io/badge/MSRV-1.88.0-blue?logo=rust)](rust-toolchain.toml)
[![Docs](https://img.shields.io/badge/docs-transist.ai-blue)](https://transist.ai/docs)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL%202.0-blue.svg)](LICENSE)

## Why Transist?

Running a tool locally puts it close to your data. You still need to decide
what it may do and how to recover if it stops halfway through a task.

| Property | What Transist 0.2.0 provides in governed mode |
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

## Who can approve the next step?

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

## Getting Started

These examples use **0.2.0**. [Verify the archive][verification] before
extracting it. For another version, use the guides from its release tag.
You need Python 3 on a [supported Linux or macOS target][platforms].
Linux also needs bubblewrap and usable user namespaces.

### Governed execution

Follow the [governed walkthrough][trusted-walkthrough] to try the report
example offline. In a fresh governed home, import the demo public trust
root, install the signed workflow and plugin, and grant access to one workspace.
The signatures establish trust in the packages; the workspace grant controls
where they may write. The walkthrough also covers cancellation, retry, and
evidence export.

To try a review with a separate reviewer key, follow the
[sign-off demo and offline receipt verification][manual-gates].

### Standalone evaluation

For a quick local run, use Bash and `jq` from the extracted archive root.
Standalone mode uses a permissive policy by default. This example needs no
explicit grants or trust verification, even though the packages are signed.

[Run the standalone example](#run-the-standalone-example). On success, the
script prints the run status and the report:

```text
{
  "run_id": "qs",
  "status": "success"
}
subject=demo
status=completed
```

See the [Standalone Quickstart][standalone-guide] for a longer walkthrough.

## Installation and verification

Pick the archive for your platform and [verify it before extracting or
running it][verification]. Linux archives require `transist-sandbox-launcher`
beside `transist`; macOS archives do not include it. See [Supported Platforms][platforms]
and [Installation and Local Setup][installation] for prerequisites and setup.
Verify against the committed `transist-release.minisign.pub`, not a key from
an unverified download. Use an explicit `--home` per command for evaluation;
this keeps your usual runtime home and saved preference unchanged.

The supported distribution is the signed binary archive, not a public Rust
library. The archive has its own distribution README. To build from source,
use the full checkout and Rust `1.88.0`; see
[Build From Source](ARCHITECTURE.md#build-from-source).

## Release status and compatibility

Transist 0.2.0 is a public beta. Versioned public interfaces are protected
within a minor line. Minor releases may introduce documented breaking changes
until `1.0.0`. Bundled workflows and plugins still use version `0.1.0`.

Keep the old home and matching binary for unfinished runs. You can inspect
older records with 0.2.0, but you cannot resume those runs. See the
[0.2.0 release notes][release-notes] and [Compatibility and Stability][compatibility].

## Where to go next

- **Extend Transist:** Read the [Workflow Schema](docs/public/reference/workflow-schema.md),
  [Plugin Manifest](docs/public/reference/plugin-manifest.md), and
  [Workflow Patterns Cookbook](docs/public/guides/authoring/workflow-patterns-cookbook.md).
- **Optional AI-assisted authoring:** The archive and checkout contain the
  complete tracked `.agents/skills/` tree as ancillary authoring guidance, not
  a runtime, API, or schema contract. See
  [AI-Assisted Authoring With Repo Skills](docs/public/guides/authoring/ai-assisted-authoring-with-repo-skills.md).
- **Bundled examples:** Explore the [Getting Started Demos](workflows/demos/getting_started/README.md).
  The separate catalogs below are optional, not prerequisites.
- **Workflow examples:** Browse the separate [transist-workflows](https://github.com/transist-ai/transist-workflows) catalog (repository access required).
- **Plugin examples:** Browse the separate [transist-plugins](https://github.com/transist-ai/transist-plugins) catalog for integrations through the formal `adapter + plugin + action` interface.
- **Operate and inspect:** See the [Handbook](docs/public/handbook/README.md),
  [CLI Reference](docs/public/reference/cli.md), and
  [Companion Server Guide](docs/public/guides/inspection/companion-http-server-in-practice.md).
- **Understand the design:** See [Architecture](ARCHITECTURE.md),
  [Kernel Contract](docs/developer/architecture/kernel-contract.md), and
  [Roadmap](ROADMAP.md).

## License & Support

Transist is licensed under [MPL-2.0](LICENSE). See [Support](SUPPORT.md) for
help, [Contributing](CONTRIBUTING.md) to participate, and
[Security](SECURITY.md) for private vulnerability reporting. See also the
[Maintainers](MAINTAINERS.md) and [Code of Conduct](CODE_OF_CONDUCT.md).

## Run the standalone example

Start in the [verified archive root](#standalone-evaluation) with Bash and `jq`.

The script calls the archive binary directly and creates a temporary home.
To inspect the successful run before cleanup, add `read -r` before `exit 0`.
On timeout or if runner shutdown cannot be confirmed, it prints and retains
its temporary directory. From the archive root, inspect it with
`./bin/transist --home <directory>/home runs show qs` and do not remove it
until the detached runner has stopped.

```bash
(
  set -eu
  archive=$(pwd -P)
  scratch=$(mktemp -d "${TMPDIR:-/tmp}/transist-quickstart.XXXXXXXX") || exit 1
  cleanup=yes
  trap 'if [ "$cleanup" = yes ]; then rm -rf -- "$scratch"; else
    printf "Kept for inspection: %s\n" "$scratch" >&2; fi' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  physical=$(cd -- "$scratch" && pwd -P)
  scratch=$physical
  mkdir "$scratch/workspace"
  cd -- "$scratch/workspace"
  demo() { "$archive/bin/transist" --home "$scratch/home" "$@"; }

  demo home init --mode standalone
  demo plugins install --path "$archive/plugins/shell/plugin.yaml"
  demo workflows install --approve \
    --path "$archive/examples/quickstart/quickstart.workflow.yaml"

  cleanup=no
  launch=$(demo workflows run quickstart.demo@0.1.0 --run-ref qs \
    --input subject=demo --ui plain --format json) || exit 1
  pid=$(jq -er '.runner_pid | select(type == "number" and . > 0)' <<< "$launch") || exit 1
  for ((i = 0; i < 60; i++)); do
    if ! record=$(demo runs show qs --format json) ||
       ! status=$(jq -er '.status | strings' <<< "$record"); then
      printf 'Could not inspect run qs\n' >&2
      exit 1
    fi
    case "$status" in
      success|failed|canceled|blocked)
        if ! kill -0 "$pid" 2>/dev/null; then
          cleanup=yes
          printf '%s\n' "$record" | jq '{run_id, status}'
          [ "$status" = success ] || exit 1
          cat "$scratch/home/runs/run_qs/artifacts/write_report/execution_001/evidence/"*summary.txt
          exit 0
        fi
        ;;
    esac
    sleep 1
  done
  printf 'Timed out waiting for run qs (last status: %s)\n' "$status" >&2
  exit 1
)
```

[trusted-walkthrough]: docs/public/guides/trust/trusted-execution-walkthrough.md
[standalone-guide]: docs/public/guides/getting-started/quickstart.md
[verification]: docs/public/reference/release-artifact-verification.md
[platforms]: docs/public/reference/supported-platforms.md
[installation]: docs/public/guides/getting-started/installation-and-local-setup.md
[manual-gates]: docs/public/handbook/03-inspection-and-recovery/03-manual-gates.md#offline-review-on-two-machines
[release-notes]: docs/public/releases/0.2.0.md
[compatibility]: docs/public/reference/compatibility-and-stability.md
[limitations]: docs/public/reference/known-limitations.md
