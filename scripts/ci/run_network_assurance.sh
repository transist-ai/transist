#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

if [[ $# -ne 0 ]]; then
  if [[ $# -ne 2 || "$1" != --target || "$2" != x86_64-unknown-linux-musl ]]; then
    echo "Usage: $0 [--target x86_64-unknown-linux-musl]" >&2
    exit 2
  fi
fi

host="$(rustc -vV | sed -n 's/^host: //p')"
case "$host" in
  *-linux-*) linux=1; command -v bwrap >/dev/null || { echo "FAIL: bubblewrap is required" >&2; exit 1; } ;;
  *-apple-darwin) linux=0 ;;
  *) echo "FAIL: unsupported native host: $host" >&2; exit 1 ;;
esac
if [[ $# -ne 0 && "$host" != x86_64-unknown-linux-musl ]]; then
  echo "FAIL: musl assurance requires a native musl host" >&2
  exit 1
fi

output="$(mktemp)"
trap 'rm -f "$output"' EXIT

# The selectors must run the named tests, not merely return Cargo's zero-test success.
cargo test --locked "$@" -p transist-adapters --lib network_assurance_ | tee "$output"
grep -Eq '^test ([[:alnum:]_]+::)*network_assurance_process_and_mcp \.\.\. ok$' "$output" || {
  echo "FAIL: native process/MCP assurance test did not pass" >&2; exit 1;
}
if [[ "$linux" == 1 ]]; then
  grep -Eq '^test ([[:alnum:]_]+::)*network_assurance_launcher_failure \.\.\. ok$' "$output" || {
    echo "FAIL: launcher failure assurance test did not pass" >&2; exit 1;
  }
fi

cargo test --locked "$@" -p transist-adapters --test host_adapters network_assurance_ | tee "$output"
grep -Eq '^test ([[:alnum:]_]+::)*network_assurance_rejects_local_allowlists \.\.\. ok$' "$output" || {
  echo "FAIL: local allowlist rejection test did not pass" >&2; exit 1;
}
