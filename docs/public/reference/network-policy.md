# Network Policy Reference

`policy.network` is the runtime-owned network governance surface for authored workflows, home defaults, adapters, and plugins.

## Authored Shape

Workflow authors declare network policy with a `network:` block at workflow and step scope.

```yaml
network:
  mode: allowlist # any | loopback | allowlist | none
  allow_hosts:
    - api.example.com
  allow_ports:
    - 443
  tls_required: true
  max_redirects: 5
```

Global home defaults live under `<home>/settings.yaml` as `network_policy:`.

## Inspect effective policy

Use `workflows check <id>@<version> --execution-policy` for current static
validation and `runs show <run-id> --execution-policy` for saved attempt policy.
The first does not prove live readiness; the second can be partial when evidence
is missing. Evidence export masks paths in its execution policy section.

For example, a plugin may succeed while a managed tunnel is denied. Inspect
the attempt's `managed_egress` denials separately from its status. A denial
does not prove an external dispatch or data delivery.

## Managed destinations

Use `managed` when a local action needs to reach specific HTTPS destinations.
The OS blocks direct external connections. A runtime proxy (the broker) checks
each new tunnel for the action and its children.

### Why managed egress supports HTTPS only

The broker can compare the requested host and port with the grant, then
check that the TLS ClientHello names the same host before opening an
upstream connection. The client verifies the server certificate. This
keeps the connection encrypted end to end without giving the broker access
to credentials or request bodies.

Plain HTTP lacks that protection. SSH uses a different handshake with no
TLS server name to check. Allowing arbitrary TCP forwarding would lose this
check, even on port 443. The broker checks the tunnel destination; it cannot
verify that encrypted traffic inside the tunnel is HTTP.

For managed Git fetches and pushes, use HTTPS URLs for both directions.
If `origin` uses SSH, you can keep it and add a separate remote, for example
`git remote add origin-https https://github.com/OWNER/REPOSITORY.git`.
Select `origin-https` in the workflow and configure HTTPS authentication
without putting credentials in the URL.

### Declare and review the destinations

Declare managed destinations directly on a `process` or `mcp` invoke.
This includes module and cleanup invokes. Do not set `managed` on HTTP,
control steps, module calls, profiles, workflows or home defaults.
Leave enclosing network policies at their default values.

```yaml
network: {mode: managed, allow_hosts: [api.example.com], allow_ports: [443], tls_required: true}
```

List 1–32 unique lowercase ASCII DNS names and 1–8 unique ports (1–65535).
Each name needs at least two labels. IP addresses, URLs, wildcards, templates,
whitespace and trailing dots are invalid. Require TLS and omit `max_redirects`
or set it to zero. Invalid names, limits or scope give `managed_egress_invalid`.
Review every combination: two names and two ports require four grants.

The `network` capability uses a separate `tunnel` operation for each pair.
Use `policy.profile: allowlist` with capability checks enabled. Include the exact grant under
`policy.allow.capabilities`:

```yaml
- {capability: network, resource: "https://api.example.com:443", operations: [tunnel]}
```

Plugin grants and existing `connect` or `redirect` grants do not cover a tunnel.
Without capability enforcement, validation reports `managed_egress_policy_required`.
Missing or revoked grants fail with `capability_not_granted`. `--local-only`
rejects managed egress with `managed_egress_local_only` for both local and
external providers. An unsupported or missing backend blocks authorization
and execution with `managed_egress_unavailable`.

Run `transist workflows authorize <id>@<version> --dry-run` with the intended
inputs. Compare the missing grants with the pairs in the workflow explanation.
Review the policy output path before applying. If inputs or grants change,
review the new plan. Authorization cannot repair an unsupported client or host.

### Host and client requirements

- **Apple Silicon macOS:** `sandbox-exec` allows outbound IPv4 TCP to the
  reserved loopback port only. It also blocks delegated DNS.
- **Linux x86-64, GNU or musl:** Bubblewrap must create private user, network
  and PID namespaces. Use the matching `transist-sandbox-launcher` from the
  same build. The launcher passes the private listener to the broker, drops
  capabilities and applies a seccomp filter before starting the plugin.
- Other targets reject this mode. The runtime has no unrestricted fallback.

The runtime sets `HTTPS_PROXY` and `https_proxy` for the action and its
children. It removes inherited `*_proxy` variables, including `NO_PROXY`,
regardless of case. Manifest and secret bindings cannot set these variables.
The URL includes a fresh password for this attempt. Never log or save it.

The client must send one HTTP/1.1 `CONNECT host:port` request with a matching
`Host` and preemptive Basic proxy authentication. Headers are limited to
8 KiB and 32 fields. Do not send a body, transfer framing, or any tunnel
bytes before the proxy responds. The proxy closes the connection on malformed
requests (400), missing or incorrect credentials (407), or denied pairs (403).

`200 Connection Established` means the proxy is ready for the first TLS
ClientHello. The proxy checks one visible server name (SNI) against the
CONNECT name before DNS. It rejects encrypted names, early data and hellos
over 64 KiB. It looks up the absolute name, checks all A and AAAA answers,
and connects once to the first checked address. Any local or special-purpose
answer blocks the tunnel. Clients must verify the server certificate.

The broker does not terminate TLS. A matching ClientHello does not prove a
completed handshake. The broker cannot see later HTTP authorities, paths,
redirects or content inside the tunnel. It cannot stop an approved service
from forwarding data. A redirect that opens a new tunnel must pass every
check again. `max_redirects` does not limit redirects inside a managed tunnel.

### Lifecycle and outcomes

Each attempt has its own broker. It accepts 32 concurrent connections by
default. Set `TRANSIST_MANAGED_EGRESS_MAX_CONNECTIONS` on the runtime host
to an integer from 1 through 128 to change this limit. Partial CONNECT
requests and active tunnels share the limit. The broker closes excess
connections and counts them under `diagnostics.limits.capacity`.
Headers, ClientHello, DNS and connect each have a five-second limit. An idle
tunnel closes after 30 seconds. An earlier action deadline takes priority.
The broker opens only for APP invoke or MCP `tools/call`. It revokes access
on a terminal result, failure, cancellation, timeout or child exit.
The broker blocks each unauthorized tunnel and records the denial. A plugin
can handle a blocked request, a connection error or a tunnel timeout and still
succeed. For example, an optional telemetry request can fail while the main
request succeeds. Plugins must report failure when required work cannot finish.
The broker does not retry requests. A broker failure that leaves the attempt
unaccounted for still turns success into `transport_error`. Cancellation and
action timeouts keep their own outcomes.

Static validation and `workflows authorize` check the local backend without
starting the plugin, binding a listener, querying DNS or loading secret values.
Linux requires a matching `transist-sandbox-launcher` and Bubblewrap. Live
preflight runs APP handshake or MCP discovery with upstream access disabled.
For managed steps, `deferred_to_preflight` means you can review missing grants
before Transist checks secret availability. Live preflight checks the secrets
after authorization. A missing secret blocks run creation.
`deferred_to_dispatch` means the runtime still needs the step's resolved inputs.
For a process `$document` read with `reviewed_by`, approval must cover that
exact revision. Rewriting the same bytes creates a revision that needs review.

### Inspect dispatches and connections

```bash
transist runs show root --transfers
transist --format json runs evidence export root
```

Both reports cover the selected run and its descendants. The first command
counts recorded external-provider dispatches. The export includes that same
`run_tree_transfer_summary` and a separate `managed_egress_summary`. The
selected run's `provenance.json` ledger remains run-local.

A local provider without `--local-only` can record zero external dispatches
and open two managed connections. One external dispatch can open none.
The broker counts a successful upstream TCP connect even if TLS later fails.
Neither count proves delivery.

To diagnose a denied tunnel, inspect
`managed_egress_summary.attempts[].diagnostics` in the JSON export.
`malformed` and `authentication` count requests without retaining their
targets. `not_allowlisted` counts authenticated requests for unapproved pairs.
`denied_by_pair` lists up to 16 distinct host and port pairs with counts.
`omitted` counts requests excluded by the size bound or secret redaction.
Treat these destinations as client input. Review each destination before
changing a workflow.

`limits` distinguishes `capacity` from `request_timeout`, `hello_timeout`,
`dns_timeout`, `connect_timeout`, `write_timeout` and `relay_timeout`.
Only observed limits appear. `transport_errors` counts connection I/O errors.
Older attempts have aggregate counters only.

Check each report's completeness separately. A complete broker zero means
no managed connections. A partial zero means none were verified and the total
is unknown (`null`). Broker evidence is independent of transfer recording,
including for legacy runs with recording disabled. See
[Storage Layout](storage-layout.md) for the evidence files.

## Resolution

- `mode` uses whole-policy replacement: step -> workflow/module -> global -> builtin.
  Module policies may narrow inherited authority, not widen it.
- A managed step uses only its own lists. The runtime sorts names and ports
  and saves their combinations with the recipe. A later change to home
  defaults cannot add a destination. The workflow explanation lists each pair.
- Other modes merge `allow_hosts` and `allow_ports` across all levels with duplicates removed.
- In HTTP allowlists, `allow_hosts` accepts normalized host names or explicit
  `scheme://host:port` origins; `allow_ports` must contain the effective port.
- `tls_required` and `max_redirects` follow the most-specific policy source.
- Builtin default: `mode: any`, empty allow-lists, `tls_required: false`, `max_redirects: 0`.

## Forwarding

When the resolved policy is non-default, the kernel emits `request.policy.network` with:

- `source`
- `mode`
- `allow_hosts`
- `allow_ports`
- `tls_required`
- `max_redirects`

The HTTP adapter enforces this block at the host boundary before every
handshake, health probe, invoke, redirect, and cancellation request.

## Enforcement Matrix

For the HTTP adapter:

- `mode: any`: unrestricted initial destination subject to normal TLS validation; cross-authority redirects remain denied and must be enumerated under `allowlist`.
- `mode: allowlist`: the HTTP adapter requires the resolved scheme, normalized host, effective port, and TLS requirement to match the authored policy. Every redirect is checked again.
- `mode: none`: the HTTP adapter opens no connection, including to loopback.
- `mode: loopback`: the HTTP adapter resolves the destination and allows it only when every result is loopback. Non-empty authored `allow_hosts` and `allow_ports` additionally narrow the permitted loopback destinations.
- `max_redirects: 0` uses the transport default of 10; a positive value sets the limit.

All HTTP modes retain normal TLS authenticity checks. An HTTP plugin's optional
`ca_cert` only adds a custom trust root; it never disables certificate-chain,
expiry, hostname, or signature validation.

## Process and MCP enforcement

| Resolved mode | Normal run | Local provider with `--local-only` |
|---|---|---|
| `allowlist` | Reject | Reject before narrowing |
| `managed` | Approved tunnels only | Reject before narrowing |
| `any` | Unrestricted outbound | Loopback only |
| `loopback` | Loopback only | Loopback only |
| `none` | No outbound connections | No outbound connections |

Platform support:

- macOS: enforced with `sandbox-exec`. `loopback` denies `network-outbound` while allowing loopback and `network-bind`; `none` denies `network-outbound` including loopback, while still allowing `network-bind`.
- Linux: enforced with `bwrap --unshare-net`, which isolates the network namespace and blocks external egress. In both `none` and `loopback` modes the runtime requires `transist-sandbox-launcher` and runs it as the private namespace root. The launcher explicitly disables loopback for `none` or enables it for `loopback`, verifies the interface state, then drops all capabilities (including `CAP_NET_ADMIN`) before the plugin executes. Bubblewrap's initial loopback state is not relied upon. Missing launcher or interface-setup errors fail closed before plugin execution. `any` mode leaves the shared namespace unchanged.
- Windows and other unsupported targets: no local sandbox backend; strict local network policy fails closed. See [Supported Platforms](supported-platforms.md).

For `process` and `mcp`, the resolved `mode: allowlist` is rejected with
`network_allowlist_unsupported`, even when the host and port lists are empty.
The sandbox alone cannot enforce an HTTP allowlist. The check applies before local-only
narrowing, regardless of provider declaration, trust, or capability grants.
`policy.profile: allowlist` is a separate capability policy.

For local `any`, `none`, and `loopback`, host and port lists are metadata;
they do not filter destinations. Local sandboxes do not enforce `tls_required`
or `max_redirects`.

Static validation checks the resolved policy and sandbox plan; it does not prove
native isolation. The network assurance tests execute process and MCP payloads
on Linux glibc, Alpine musl, and macOS Apple Silicon. They check loopback and
outbound denial using native sandbox backends. Missing isolation fails the check.
These tests are part of platform smoke and security regression checks; a local
or hosted result is evidence only for the host and revision tested.

## Migration example

For a process or stdio MCP client that supports authenticated CONNECT, use the
[managed declaration and grant](#managed-destinations). Adapt raw-socket plugins
first. SSH, QUIC and clients that ignore the proxy have no direct external route.
Check the actual client and its children before migrating.

If you need the host to check HTTP requests and redirects, use an HTTP plugin
action. For example, apply this network block to that HTTP step:

```yaml
network:
  mode: allowlist
  allow_hosts:
    - api.example.com
  allow_ports:
    - 443
  tls_required: true
  max_redirects: 5
```

Configure the HTTP plugin for the intended endpoint and action. Check its
inputs, secret delivery policy, and grants separately. HTTP checks each request
and redirect against the policy. Under `--local-only`, the loopback ceiling
still applies; a remote destination remains blocked.

If the work must remain local, explicitly choose `none` for no outbound
connections or `loopback` for loopback only, as needed by the action. Review
workflow, module, step, cleanup, and home defaults when finding the resolved
mode. Do not select `any` as a fix or treat host/port metadata as enforcement.

For a run with a pinned unsupported policy, review a new workflow definition and
start a fresh run. Respect immutable installed identities: use new reviewed
captures and signatures, and a fresh home if the same version conflicts. Do not
edit stored recipes. Existing history remains inspectable; pending affected
work is denied and replay cannot create a new run from the unsupported recipe.

For managed runs, retry and resume use the pinned destinations and current
grants. A new attempt gets a fresh broker and password. Resume preserves
committed work. Replay starts a separate run and does not undo prior effects.
To stop access, revoke the grants and cancel active invocations. Revocation
alone does not close an existing tunnel.

## Local-Only Behavior

For `--local-only` runs, HTTP invoke steps are always capped at
`policy.network.mode = loopback` unless an authored `none` policy is stricter.
This ceiling is independent of `provider_kind`, cannot be widened by an
allowlist or `any` policy, preserves authored host/port narrowing inside the
loopback ceiling, and prevents proxies and non-loopback DNS results.

Local process and MCP steps whose effective `provider_kind` is `local` are
also capped at `loopback` under `--local-only`. Resolved `any` is narrowed
to `loopback`; `none` and `loopback` are preserved. Both `allowlist` and
`managed` are rejected before this narrowing. This ensures local plugin processes cannot make
non-loopback connections even when the workflow author declares a wider
network policy. The effective `source` becomes `builtin` when the runtime
narrows the policy.

The action's `provider_kind` takes priority over the manifest's
`default_provider_kind`. If both are missing, the provider is `external`.
For otherwise supported modes, `--local-only` blocks external providers
before dispatch with `local_only_denied_external`. The adapter does not
determine locality.

## Related

- [Workflow Schema](workflow-schema.md)
- [TEP](tep.md)
- [APP](app.md)
