# Changelog

## [Unreleased]

## [0.3.0] — Managed HTTPS Egress and Execution Policy Inspection

- Add opt-in [managed egress](docs/public/reference/network-policy.md#managed-destinations)
  for process and stdio MCP steps on Apple Silicon macOS and x86-64 Linux
  (GNU and musl). Each destination needs a `tunnel` grant and a client that
  uses authenticated CONNECT and verifies TLS. `--local-only` rejects this mode.
  `runs evidence export` reports managed connections and denials separately
  from external-provider dispatches.
  A rejected or failed tunnel no longer replaces a successful plugin result.
  Per-attempt diagnostics show denied destinations, limits and connection errors.
  The broker now accepts 32 concurrent connections per attempt by default,
  configurable with `TRANSIST_MANAGED_EGRESS_MAX_CONNECTIONS` (1–128).
- Review missing grants for managed steps before live preflight checks secrets.
- Show recorded external dispatches and recording gaps across a run tree with
  `runs show --transfers` and `runs evidence export`.
- New runs always record declared external dispatches, including retries and
  cleanup. Replays use the new contract; legacy runs retain their saved mode.
  Do not use an older binary to operate on marked runs.
- **Breaking:** Resolved `network.mode: allowlist` is rejected for
  process and MCP with `network_allowlist_unsupported`, including under
  `--local-only`. Previously local sandboxes did not enforce these destinations.
  HTTP allowlists remain supported. Review a new definition and start a fresh
  run for changed pinned policy; do not edit stored recipes or widen to `any`.
  See the [migration example](docs/public/reference/network-policy.md#migration-example).
- Inspect current static execution policy with `workflows check --execution-policy`
  and saved run-tree policy with `runs show --execution-policy`. Evidence export
  includes a masked execution policy section and reports missing evidence as gaps.
- Add an offline benchmark for transfer recording time and disk usage. Pin
  Alpine `musl-dev` to `1.2.5-r14` for CI and release builds.

See the [release notes](docs/public/releases/0.3.0.md) for migration and recovery.

## [0.2.0] — Feedback and Sign-off Gates

- The feedback and signed sign-off demos now require `repo_path` for a read-only
  workspace. You can submit decisions from another directory. Use a fresh demo
  home to install the updated definitions.
- Show fresh validation results in the fullscreen TUI after adding workflow grants.
- Prompt for an optional comment and require confirmation when rejecting a manual gate in the fullscreen TUI.
- Move **Next** below **Steps** so **Details** uses the full right side of the run screen.
- Avoid a transient inspection error while a document review decision is being applied.
- Keep fullscreen text input responsive and support `~/` in signed gate file dialogs.
- Reuse wrapped Details rows when navigating or opening files from the fullscreen run screen.
- Keep the Steps list responsive by loading extra details after navigation pauses.
- Show openable local copies of pinned managed documents in the fullscreen review pane.
- The fullscreen TUI Next panel now shows short action labels instead of CLI commands. Keyboard shortcuts and action behaviour remain unchanged.
- **Breaking:** Removed the `development` runtime mode. Replace `--mode development` with `--mode standalone` in scripts. For an existing home, change only `runtime.mode` in `config.yaml` from `development` to `standalone`, then run `transist --home <path> policy validate`. `home init` does not overwrite existing configuration. Historical run records retain their original mode.
- `control.gate.manual` records direct feedback. Actor identity is optional;
  only Request changes requires a comment.
- Feedback decisions require `--review-id` for plain feedback or
  `--review-request-id` for document feedback. Reuse the same ID on retry.
- `control.gate.signoff` requires signed approval or rejection in governed mode.
  Standalone mode records a skip and continues.
- Offline signing uses exact grants and supports receipt export. Identical signed
  submissions reuse the original receipt, including after key removal.
- `approvers grant` and `revoke` support independent `--all-signoffs` and
  `--all-decisions` selectors. Grants apply only to the selected workflow version.
- Central inspection receives gate history, comments, reviewer identities and signed evidence with key fingerprints. Review order no longer depends on timestamps.
- Definitions must replace `with.verified_authorization`. Old runs remain
  inspectable but cannot execute under the new gate contract.
- Added bundled demo 12 for offline signing and governed sign-off.
- Updated the Rust `serde_json` dependency to `1.0.157`.

See the [release notes](docs/public/releases/0.2.0.md) for adoption and recovery.

## [0.1.6] — Run Inspection and Document Review

- Open stderr directly from a failed step when it was captured, and page
  through the inspection UI's event timeline without re-entering filters.
- Make run status, copyable run IDs, and nested-run links easier to find.
- Fix bundled Shell `exec` rejecting document-review decisions when a reviewer
  requests changes. The complete decision is forwarded to the drafting command.
- Refresh the bundled Shell and quickstart signatures under a rotated demo trust
  root. Use a fresh demo home if the previous Shell payload is already installed.
- Update the Rust dependencies `anyhow`, `clap`, `jsonschema`, `lru`, and `sha2`.

Runtime, admin, and server use `0.1.6`; bundled packages and exact catalog pins
remain `0.1.0`. See the [release notes](docs/public/releases/0.1.6.md).

## [0.1.5] — Concurrent Initialization Fix

- Update `curve25519-dalek` to 5.1.0 for RUSTSEC-2026-0620.
- Fix a temporary-file collision during concurrent initialization of the same Transist home.
- Keep dynamic Linux sandbox setup details out of launcher stderr while retaining diagnostic exit categories.
- Show only supported options in `transist workflows install --help`.
- Document the governed quickstart using the signed release archive.

Runtime, admin, and server use `0.1.5`; bundled packages and exact catalog pins
remain `0.1.0`. See the [release notes](docs/public/releases/0.1.5.md).

## [0.1.4] — Nested Run Inspection

- Navigate nested runs, gate history, and pinned review documents from the
  `transist-server` inspection UI. Suggested gate commands use the root run ID.
- Keep tab navigation at the tab bar and default output views to the current
  execution instead of falling back to an older one.
- Update `url` to 2.5.9 and `form_urlencoded` to 1.2.3 for RUSTSEC-2026-0592.

Runtime, admin, and server use `0.1.4`; bundled packages and exact catalog pins
remain `0.1.0`. See the [release notes](docs/public/releases/0.1.4.md).

## [0.1.3] — Schema Validation and Path Safety

- Upgrade Rust JSON Schema validation to `jsonschema` 0.61.2. Installed workflow
  receipts from the previous validator revision are revalidated without rewriting
  the install index during checks.
- Reject percent-encoded parent-directory segments in plugin schema paths and
  references. Use package-relative paths without parent traversal instead.

Runtime, admin, and server use `0.1.3`; bundled packages and exact catalog pins
remain `0.1.0`. See the [release notes](docs/public/releases/0.1.3.md).

## [0.1.2] — Evidence and Handshake Diagnostics

- Report process stdout closure before the APP handshake response as a transport
  failure rather than a timeout, in both live preflight and invocation diagnostics.
  Handshake deadline expiry remains a timeout; stdout read errors are transport failures.
- Correct external-transfer evidence SHA-256 references to match the exact JSON
  bytes persisted by the artifact store. Historical records are not rewritten.
- Capture actual adapter invocation start and finish timestamps independently of
  monotonic elapsed duration, including failure and cancellation results. Existing
  invocation records retain their original timestamps.

Runtime, admin, and server use `0.1.2`; bundled packages and exact catalog pins
remain `0.1.0`. See the [release notes](docs/public/releases/0.1.2.md).

## [0.1.1] — Bounded Loop Routing Fix

- Newly compiled bounded loops take their normal successor at the activation-local
  `max_iters` cap instead of silently skipping it. Approval guards still run and
  must succeed before parent publication; exhaustion never implies approval.
- Recipes explicitly pin loop-routing version 1. Prepared unmarked recipes,
  including their resume and replay paths, retain legacy routing. Adoption requires
  newly compiled recipes and new runs; preserve matching runtime/home pairs and
  never strip routing metadata or downgrade marked homes.
- Marked loop guards use null for a declared body's initial, reset or suspended
  business output, allowing iteration startup/re-entry without reusing old results
  or approvals. Truly unknown references and malformed predicates remain fail-closed.
- Prospective validation, explanations and inspection include cap-inclusive exits
  and check downstream authority, schemas and prerequisites before run birth.
- Updated workspace dependencies and refreshed third-party notices.

Runtime, admin, and server use `0.1.1`. Bundled workflows, modules, plugins, and
exact catalog pins remain `0.1.0`; schema and protocol identifiers remain `v1`.
See the [release notes](docs/public/releases/0.1.1.md) for adoption and recovery.

## [0.1.0] — Initial Public Beta

Transist is a governed local execution runtime for explicit AI and automation
workflows. This initial public release provides:

- Declarative workflows, typed step outputs, reusable modules, managed documents,
  and human review bound to exact document revisions.
- Immutable run recipes, durable local execution history, and explicit retry,
  resume, replay, cancellation, and terminal cleanup.
- Process, HTTP, and MCP adapters behind versioned plugin/action boundaries.
- Governed signature verification, explicit capability policy, secret references,
  and local-only execution; trust creation stays in `transist-admin`.
- CLI and terminal inspection, a read-only companion HTTP API, and Prometheus metrics.
- Signed binary evaluation bundles for six Linux and macOS targets, with a bundled
  shell plugin, offline quickstart, and demo workflows.

Runtime, bundled package releases, and exact pins use `0.1.0`; runtime-owned
schema and protocol identifiers use `v1`. Transist is pre-1.0: no surface is
promised stable or production-ready. Windows, distributed scheduling, and a
public Rust library distribution are not supported.

See the [release notes](docs/public/releases/0.1.0.md),
[compatibility policy](docs/public/reference/compatibility-and-stability.md), and
[known limitations](docs/public/reference/known-limitations.md).
