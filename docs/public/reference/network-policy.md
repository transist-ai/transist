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

## Managed destinations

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
or set it to zero. Review every host and port combination.

The `network` capability uses a separate `tunnel` operation for each pair.
Use `policy.profile: allowlist` and include the exact grant under
`policy.allow.capabilities`:

```yaml
- {capability: network, resource: "https://api.example.com:443", operations: [tunnel]}
```

Plugin grants and existing `connect` or `redirect` grants do not cover a tunnel.
Missing or revoked grants fail with `capability_not_granted`. `--local-only`
rejects managed egress with `managed_egress_local_only` for both local and
external providers. An unsupported or missing backend blocks authorization
and execution with `managed_egress_unavailable`.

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

Each attempt has its own broker. It accepts up to eight connections at once.
Headers, ClientHello, DNS and connect each have a five-second limit. An idle
tunnel closes after 30 seconds. An earlier action deadline takes priority.
The broker stays closed during discovery and shuts down before child teardown.
An authenticated policy denial overrides a successful plugin result with
`PolicyDenied`. A broker transport failure gives `TransportError`. Cancellation
and timeout keep their own outcomes. The broker does not retry the request.

Static validation and `workflows authorize` check the local backend without
starting the plugin, binding a listener, querying DNS or loading secret values.
Linux requires a matching `transist-sandbox-launcher` and Bubblewrap. Live
preflight runs APP handshake or MCP discovery with upstream access disabled.
`deferred_to_dispatch` means the runtime still needs the step's resolved inputs.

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
| `any` | Unrestricted outbound | Loopback only |
| `loopback` | Loopback only | Loopback only |
| `none` | No outbound connections | No outbound connections |

Platform support:

- macOS: enforced with `sandbox-exec`. `loopback` denies `network-outbound` while allowing loopback and `network-bind`; `none` denies `network-outbound` including loopback, while still allowing `network-bind`.
- Linux: enforced with `bwrap --unshare-net`, which isolates the network namespace and blocks external egress. In both `none` and `loopback` modes the runtime requires `transist-sandbox-launcher` and runs it as the private namespace root. The launcher explicitly disables loopback for `none` or enables it for `loopback`, verifies the interface state, then drops all capabilities (including `CAP_NET_ADMIN`) before the plugin executes. Bubblewrap's initial loopback state is not relied upon. Missing launcher or interface-setup errors fail closed before plugin execution. `any` mode leaves the shared namespace unchanged.
- Windows and other unsupported targets: no local sandbox backend; strict local network policy fails closed. See [Supported Platforms](supported-platforms.md).

For `process` and `mcp`, the resolved `mode: allowlist` is rejected with
`network_allowlist_unsupported`, even when the host and port lists are empty.
Neither local sandbox filters destinations. The check applies before local-only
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

If a local process or MCP action needs destination filtering, move that work to
an HTTP plugin action. For example, apply this network block to that HTTP step:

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

## Local-Only Behavior

For `--local-only` runs, HTTP invoke steps are always capped at
`policy.network.mode = loopback` unless an authored `none` policy is stricter.
This ceiling is independent of `provider_kind`, cannot be widened by an
allowlist or `any` policy, preserves authored host/port narrowing inside the
loopback ceiling, and prevents proxies and non-loopback DNS results.

Local process and MCP steps whose effective `provider_kind` is `local` are
also capped at `loopback` under `--local-only`. Resolved `any` is narrowed
to `loopback`; `none` and `loopback` are preserved. Resolved `allowlist` is
rejected before this narrowing. This ensures local plugin processes cannot make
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
