# Transist

**Governed execution for AI and automation at the edge.**

Transist runs explicit workflows on devices and machines. Operators choose which
workflows and plugins to trust, set limits on what they may do, and inspect what
happened after a run. The runtime keeps its execution history on the machine and
needs no hosted service.

[Download a published release](https://github.com/transist-ai/transist/releases/latest) ·
[Governed walkthrough][trusted-walkthrough] ·
[Documentation](docs/public/overview.md) · [Vision](VISION.md)

This README covers **0.2.0**. For an older download, use the guides from its
release tag. Before upgrading, keep the old home and matching binary for any
unfinished runs. See the [0.2.0 release notes][release-notes].

[![Mainline Validation](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml)
[![Security Scan](https://github.com/transist-ai/transist/actions/workflows/security.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/security.yml)
[![Release](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml/badge.svg)](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml)
[![MSRV](https://img.shields.io/badge/MSRV-1.88.0-blue?logo=rust)](rust-toolchain.toml)
[![Docs](https://img.shields.io/badge/docs-transist.ai-blue)](https://transist.ai/docs)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL%202.0-blue.svg)](LICENSE)

## Who can approve the next step?

In the bundled [signed sign-off demo][manual-gates], a workflow pauses at
`publish-review` before it prints a message. The operator inspects the waiting
run and exports its review request. A reviewer signs that request on a separate
machine and keeps the private key there.

In governed mode, Transist checks the signature and the reviewer's current
grant. The grant must cover this workflow version, gate, and outcome. A key
allowed to approve needs a separate grant to reject. An accepted approval lets
the workflow continue; an accepted rejection stops it. Neither gives the
workflow new permissions.

Export the decision receipt to verify offline what the reviewer's key signed.
The receipt does not prove who was present. Check the run history to see
whether the next step actually ran.

- **Routine feedback** (`control.gate.manual`) records approval, rejection, or
  a request for changes. A reviewer name is optional and self-reported.
- **Signed sign-off** (`control.gate.signoff`) requires a signed decision in
  governed mode. Standalone records a skip and continues. A skip produces no
  decision receipt and cannot count as approval.

## What 0.2.0 provides

| Outcome | Mechanism in 0.2.0 | Practical limit |
| --- | --- | --- |
| Signed workloads | Governed mode verifies signed workflows and plugins against imported public trust roots. | A valid signature does not grant permission to act. |
| Bounded authority | Governed mode evaluates declared capabilities against a local allowlist. | Approvals cannot add missing grants. Isolation varies by adapter and platform. |
| Execution evidence | Local history records run state, decisions, and available artifacts and evidence for inspection and recovery. | History is not tamper-proof. Recovery does not undo external effects or guarantee exactly-once execution. |
| Offline governance | Installed packages, trust roots, and policy can support execution without a hosted control service. | Binaries and dependencies must already be present. Remote dependencies cannot be used while unavailable. |
| Data sovereignty | Run records stay in the local home. `--local-only` denies declared external providers and restricts applicable network access to loopback. | This is not a network firewall. An empty transfer ledger does not prove zero egress. |

## How a run works

1. Author a workflow, resolve its dependencies, and validate it into a stored
   recipe: the execution plan the runtime follows. The recipe is not a copy of
   every signed source file.
2. In governed mode, installation checks package trust. Create keys and sign on
   an administrative machine with `transist-admin`; import only public roots
   into `transist`. Installation does not grant action capabilities or start a run.
3. Before execution and at dispatch boundaries, the runtime applies the relevant
   local checks. External work runs through `adapter + plugin + action`.
4. Inspect the recorded results and choose whether to retry, resume, or replay.
   Orchestration is deterministic; external results and effects can vary.
   Evidence supports audits but does not confer compliance.

## Getting Started

### Governed evaluation

Follow the [Trusted Governed Execution Walkthrough][trusted-walkthrough] to
try the report example offline. Start with a verified archive and the
prerequisites below. In a fresh governed home, import the demo public trust
root, install the signed workflow and plugin, and grant access to one workspace.
The signatures establish trust in the packages; the workspace grant controls
where they may write. The walkthrough also covers cancellation, retry, and
evidence export.

To try a review with a separate reviewer key, follow the
[signed sign-off demo and offline receipt verification][manual-gates].

### Isolated standalone evaluation

Use Bash, Python 3, and `jq` on a [supported Linux or macOS target][platforms].
Linux also needs bubblewrap and usable user namespaces. Start in the verified,
extracted **0.2.0 archive root**. The block calls the archive binary directly.
Standalone defaults to permissive policy, so this demo needs no explicit grants
or trust verification, even though the archive includes package signatures.

The block prints the last observed run and its evidence before cleanup. To
inspect interactively on success, insert a pause before the subshell ends.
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

Expect run `qs` to show `success` and the report to contain `subject=demo`
and `status=completed`. See the [Standalone Quickstart][standalone-guide] for
a longer walkthrough.

## Install

Pick the archive for your platform and [verify it before extracting or
running it][verification]. Linux archives require `transist-sandbox-launcher`
beside `transist`; macOS archives do not include it. See [Supported Platforms][platforms]
and [Installation and Local Setup][installation] for prerequisites and setup.
Verify against the committed `transist-release.minisign.pub`, not a key from
an unverified download. Use an explicit `--home` per command for evaluation;
this keeps your usual runtime home and saved preference unchanged.

The supported distribution is the signed binary archive, not a public Rust
library. The archive has its own distribution README, not this repository
README. To build from source, use the full checkout and Rust `1.88.0`; see
[Build From Source](ARCHITECTURE.md#build-from-source).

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
- **Check compatibility:** Transist is a public beta. Versioned public surfaces
  are protected within a minor line; minor releases may introduce documented
  breaking changes. Stability begins at `1.0.0`. See the
  [0.2.0 release notes][release-notes],
  [Compatibility and Stability][compatibility], and [Known Limitations][limitations].
- **Understand the design:** See [Architecture](ARCHITECTURE.md),
  [Kernel Contract](docs/developer/architecture/kernel-contract.md), and
  [Roadmap](ROADMAP.md).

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
[release-notes]: docs/public/releases/0.2.0.md
[compatibility]: docs/public/reference/compatibility-and-stability.md
[limitations]: docs/public/reference/known-limitations.md
