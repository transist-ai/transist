# Known Limitations

Use this page to check what the runtime can enforce before a run and what
the recorded evidence can tell you afterward.

## Network Policy

**Local destination filtering requires managed egress.** Resolved `allowlist`
policies for `process` and `mcp` still fail with `network_allowlist_unsupported`,
including under `--local-only`. The HTTP adapter enforces its own allowlist
and checks each redirect. See the
[migration example](network-policy.md#migration-example). Use `none` to block
outbound connections or `loopback` to limit them to loopback.

- **Managed egress requires a proxy-aware HTTPS client.** The action and its
  children must use authenticated HTTP CONNECT and verify the server
  certificate. Raw TCP, SSH, QUIC, and clients that ignore the proxy have no
  direct route. Raw-socket plugins need adaptation.
- **The broker checks each new tunnel.** It checks the CONNECT host and port,
  the visible TLS server name, and the resolved addresses. It does not
  terminate TLS or verify that the handshake completes. It cannot inspect
  HTTP authorities, paths, redirects, or content inside the tunnel, or control
  forwarding by an approved service.
- **`--local-only` rejects managed egress** with `managed_egress_local_only`
  for either provider kind. For other supported modes, it rejects declared
  external providers and caps HTTP and local process and MCP steps at
  `loopback`. It preserves a stricter `none` policy.

See [Network Policy](network-policy.md) for exact grants, proxy limits and
client requirements.

## Run Provenance and Evidence

**Zero recorded dispatches does not prove that no data left the machine.**
A record identifies dispatch to a declared external provider. It does not
confirm delivery or measure network traffic.

- **Locality is declared.** The runtime uses the action's `provider_kind`,
  then the manifest's `default_provider_kind`, then `external`. A plugin
  incorrectly declared `local` can be missing from the ledger.
- **New runs always record dispatches.** This includes standalone runs,
  retries, and automatic or explicit cleanup. Local-only runs block declared
  external calls before dispatch. Legacy runs without the recording marker
  retain their original mode.
- **The ledger covers one run.** A parent's `external_transfer_summary.count`
  can be zero while a child records two dispatches. Use
  [`runs show --transfers`](cli.md#run-tree-transfer-report) or
  [`runs evidence export`](cli.md#runs-evidence-export-run-id) for the tree report.
  The report counts valid files, including files written before the ledger
  catches up at finalization.
- **A partial report explains gaps.** A disabled run can show zero with
  `recording_disabled`. An unreadable child shows zero with `unknown` recording.
  A local-only run can show a complete zero with recording enabled.
  `complete` describes only the records checked.
- **Payload details are limited.** Newly covered dispatches record minimal
  validated plugin identity and optionally an HTTP(S) hostname and effective
  port, without an input hash. Ordinary trusted dispatches retain their
  existing fields, including a hash of serialized input when available. That
  input can differ from the outbound payload. The runtime
  omits `bytes_sent` because it does not measure transport bytes.
  `redaction_applied` is always `false` in `transist.external_transfer.v1`.
  The ledger provides no data loss prevention or compliance guarantee.
- **A dispatched attempt can have an uncertain outcome.** Recording can fail
  after dispatch; this does not prove that the external action failed.
  An interrupted attempt that may have dispatched is reported as an
  `interrupted_execution` gap.
- **Managed connections are counted separately.** A declared local provider
  can have zero recorded external dispatches and two broker connections.
  The evidence export counts successful upstream TCP connections even if TLS
  later fails. A complete broker zero covers only managed connections; a
  partial zero leaves the total unknown.

## Approval Evidence

- **Manual feedback** (`control.gate.manual`) accepts an optional, self-reported
  reviewer name. The name alone does not authenticate the reviewer.
- **Governed sign-off** (`control.gate.signoff`) requires a signed approval or
  rejection. The runtime verifies the signature and the approver's current
  grant for the workflow version, gate and outcome. Standalone and development
  homes record a skip and continue. A skip is not approval, even with
  `--trusted-execution`. See [Runtime Modes](runtime-modes.md).
- **Verification is local.** An Ed25519 signature proves key control,
  not human presence or trusted signing time. The runtime trusts protected home
  state and local OS administration. Whole-home cloning or rollback is outside
  this guarantee. Independent homes need distinct installation IDs.

## Design Boundaries

- **Readiness describes current conditions.** `workflows check` creates no run.
  For an existing run, use `runs show` for the latest saved state and the
  [execution records and events](storage-layout.md) for history.
  `runs preflight` repeats checks and saves the latest result.
  `runs capabilities` compares recorded requirements with current policy.
- **Policy history has evidence limits.** `runs show --execution-policy` reads
  saved requests and verified broker evidence, not current grants. Missing
  evidence gives a partial report or unknown fields. Static workflow policy
  inspection does not prove live readiness or grant authority. Evidence export
  masks paths only in its execution policy section.
- **Authorization is explicit.** Installation and run creation grant no
  permissions. Review missing grants with `workflows authorize` or the TUI,
  then recheck after applying them.
- **Trust-root removal is local lifecycle only**: `transist trust remove <key-id> --yes` affects future verification on that machine, but it is not historical revocation and does not rewrite prior run records.
- **Snapshot export is local and read-only**: `transist runs snapshot export` builds a validated snapshot from local inspection and local metrics state only. It does not enable central sync, mutate runs, or expose a new HTTP API.

## Plugin Packaging

Plugin installation, signing and verification accept a plugin directory or
`plugin.yaml` path. The v1 format does not support plugin archives.

## Filesystem Policy

- **`workspace_access.mode: custom` is unsupported**: The `custom` mode and its workspace-relative `read_allow_paths` / `write_allow_paths` allow-lists were never enforced precisely by either sandbox backend. The runtime rejects `custom` before dispatch with `filesystem_custom_mode_unsupported` on both Linux and macOS. Use `read_only` for workspace write protection and the top-level `read_allow_paths` / `write_allow_paths` for external path grants.
- **macOS is not complete same-user host read isolation**: The macOS `sandbox-exec` backend protects the Transist home, shared `.transist-staging` parent, and general temporary parent, reopening only the current plugin package, workspace, declared external paths, current invocation staging root, and exact runtime-temporary root. External grants cannot reopen a protected parent. Unrelated files readable by the same user remain readable because `allow default` is required for `fork` safety with `CoreServices.framework`. On Linux, both read and write boundaries are enforced by `bwrap`.
- **The built-in `full` policy grants no external paths.** Local `process` and
  `mcp` steps still use the platform sandbox. A declared `workspace.access: read_only`
  prevents workspace writes even if another policy specifies `full`.
- **Linux external grants require existing paths.** `bwrap` must bind-mount
  each target. The runtime rejects missing `read_allow_paths` and
  `write_allow_paths` targets before dispatch. macOS can grant access to a
  path before it exists.

## Platform Support

- Official release targets are `x86_64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-apple-darwin`, `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu`, and `aarch64-unknown-linux-musl`.
- Managed egress supports only `aarch64-apple-darwin` (Apple Silicon),
  `x86_64-unknown-linux-gnu` (glibc), and `x86_64-unknown-linux-musl` (Alpine).
  It requires `sandbox-exec` on macOS, or Bubblewrap and a matching
  `transist-sandbox-launcher` on Linux. An unsupported or missing backend fails
  with `managed_egress_unavailable`; there is no fallback.
- Required workspace tests run on the Linux glibc PR gate and are repeated by
  the local/default- and all-feature release readiness gates on Linux
  release-staging hosts. Mainline validation builds and smokes Linux glibc,
  Alpine/musl, and macOS Apple Silicon release targets. Platform smoke runs
  focused native network assurance tests on all three hosts, not the full
  workspace test suite on macOS or Alpine.
- Windows remains unsupported and is not part of the release matrix. No Windows binary, installer, or signing path is published.

## Release Validation

- **Coverage is an evidence signal, not a threshold**: the canonical release
  gate generates HTML, LCOV, and text reports, but the repository does not claim
  a universal percentage threshold.
- **Hosted release controls remain external**: local validation can run the
  pinned checks and exact clean-tree dry run, but it cannot attest to GitHub
  Actions checks, protected-tag rules, release-environment reviewers, CodeQL,
  or final GitHub attestations. Release staging must still pass the exact-SHA
  hosted mainline and security gates.

## Support

- Response times for support and non-critical issues are not guaranteed.
- See [Support](../../../SUPPORT.md) for general inquiries and
  [Security](../../../SECURITY.md) for supported versions and vulnerability reporting.
