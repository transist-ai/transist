# Transist

**Governed execution for AI and automation at the edge.**

Transist runs explicit workflows on devices, machines, and edge infrastructure.
Operators control which workloads to trust, what they may do, and how to inspect
and recover runs. No hosted service or separate checkout is required to evaluate it.

[Download v0.1.6](https://github.com/transist-ai/transist/releases/tag/v0.1.6) ·
[Trusted walkthrough][trusted-walkthrough] ·
[Documentation](docs/public/overview.md) · [Vision](VISION.md)

[![Mainline Validation](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/main-ci.yml)
[![Security Scan](https://github.com/transist-ai/transist/actions/workflows/security.yml/badge.svg?branch=main)](https://github.com/transist-ai/transist/actions/workflows/security.yml)
[![Release](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml/badge.svg)](https://github.com/transist-ai/transist/actions/workflows/release-eligibility.yml)
[![MSRV](https://img.shields.io/badge/MSRV-1.88.0-blue?logo=rust)](rust-toolchain.toml)
[![Docs](https://img.shields.io/badge/docs-transist.ai-blue)](https://transist.ai/docs)
[![License: MPL-2.0](https://img.shields.io/badge/license-MPL%202.0-blue.svg)](LICENSE)

## Why govern local execution?

**You trust a signed workflow. Does that let it run in any workspace?**

In the [governed quickstart][trusted-walkthrough], the bundled workflow uses
the `shell` plugin to write a report. Your local policy grants access to one
workspace. Start the same workflow from a different directory and the signature
still checks out, but the grant no longer matches. Transist blocks execution
before the first shell command runs.

In the approved workspace, cancel the run during its six-second wait, then retry
it. Use the same run reference to inspect the cancellation and retry on your
machine. The report in `summary.txt` shows what the workflow produced. The
evidence export identifies the workflow and plugin by digest and signer key ID.

Some workflows also pause for [manual review][manual-gates]. In v0.1.6, the
run records the actor and reason but does not verify the reviewer's identity.
If a step requires approval of a specific managed document revision, changing
the revision requires a new approval. Neither approval nor a model's
recommendation overrides local policy.

## What v0.1.6 provides

| Outcome | Mechanism in v0.1.6 | Practical limit |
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
root, install the signed packages, and grant the exact capabilities the workflow
needs. The demo uses no production keys or manual gates.

### Isolated standalone evaluation

Use Bash, Python 3, and `jq` on a [supported Linux or macOS target][platforms].
Linux also needs bubblewrap and usable user namespaces. Start in the verified,
extracted **v0.1.6 archive root**. The block calls the archive binary directly.
Standalone defaults to permissive policy, so this demo needs no explicit grants
or trust verification, even though the archive includes package signatures.

The block prints the last observed run and its evidence before cleanup. To
inspect interactively on success, insert a pause before the subshell ends.
On timeout or if runner shutdown cannot be confirmed, it prints and retains
its temporary directory. Inspect it with `transist --home <directory>/home`
and do not remove it until the detached runner has stopped.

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
  breaking changes. Stability begins at `1.0.0`. Keep the old home, reviewed
  bundle, and matching binaries together for recovery. See the
  [v0.1.6 release notes][release-notes],
  [Compatibility and Stability][compatibility], and [Known Limitations][limitations].
- **Understand the design:** See [Architecture](ARCHITECTURE.md),
  [Kernel Contract](docs/developer/architecture/kernel-contract.md), and
  [Roadmap](ROADMAP.md).

## License & Support

Transist is licensed under [MPL-2.0](LICENSE). See [Support](SUPPORT.md) for
help, [Contributing](CONTRIBUTING.md) to participate, and
[Security](SECURITY.md) for private vulnerability reporting. See also the
[Maintainers](MAINTAINERS.md) and [Code of Conduct](CODE_OF_CONDUCT.md).

[trusted-walkthrough]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/guides/trust/trusted-execution-walkthrough.md
[standalone-guide]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/guides/getting-started/quickstart.md
[verification]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/reference/release-artifact-verification.md
[platforms]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/reference/supported-platforms.md
[installation]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/guides/getting-started/installation-and-local-setup.md
[manual-gates]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/handbook/03-inspection-and-recovery/03-manual-gates.md
[release-notes]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/releases/0.1.6.md
[compatibility]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/reference/compatibility-and-stability.md
[limitations]: https://github.com/transist-ai/transist/blob/v0.1.6/docs/public/reference/known-limitations.md
