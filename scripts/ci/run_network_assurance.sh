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
  x86_64-unknown-linux-gnu|x86_64-unknown-linux-musl)
    linux=1
    command -v bwrap >/dev/null || { echo "FAIL: bubblewrap is required" >&2; exit 1; }
    ;;
  aarch64-apple-darwin) linux=0 ;;
  *) echo "FAIL: unsupported native host: $host" >&2; exit 1 ;;
esac
if [[ $# -ne 0 && "$host" != x86_64-unknown-linux-musl ]]; then
  echo "FAIL: musl assurance requires a native musl host" >&2
  exit 1
fi

output="$(mktemp)"
trap 'rm -f "$output"' EXIT

# Cargo also succeeds on zero matches. Require a passing line for each case.
require_pass() {
  if ! grep -Eq "^test ([[:alnum:]_]+::)*${1} \\.\\.\\. ok$" "$output"; then
    echo "FAIL: required native test did not pass: $1" >&2
    exit 1
  fi
}

cargo test --locked "$@" -p transist-adapters --lib network_assurance_ | tee "$output"
require_pass network_assurance_process_and_mcp
require_pass network_assurance_managed_process_and_mcp
require_pass network_assurance_managed_orphan_cannot_reconnect
if [[ "$linux" == 1 ]]; then
  require_pass network_assurance_launcher_failure
  cargo test --locked "$@" -p transist-adapters --lib managed_linux_boundary | tee "$output"
  require_pass managed_linux_boundary_parent_and_execed_child
  require_pass managed_linux_boundary_rejects_bad_descriptors_before_ack
  require_pass managed_linux_boundary_setup_failures_do_not_start_plugin
else
  cargo test --locked "$@" -p transist-adapters --lib managed_macos_boundary | tee "$output"
  require_pass managed_macos_boundary
fi

cargo test --locked "$@" -p transist-adapters --test host_adapters network_assurance_ | tee "$output"
require_pass network_assurance_rejects_local_allowlists
