#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
target="${CARGO_TARGET_DIR:-$root/target}"
if [[ "$(uname -s)" != Linux ]] || ! command -v bwrap >/dev/null; then
  printf '%s\n' 'The offline walkthrough requires Linux with bubblewrap and nested user/network namespaces.' >&2
  exit 1
fi
offline=(unshare --user --map-root-user --net)
if ! "${offline[@]}" bwrap --unshare-user --unshare-net --ro-bind / / /bin/true; then
  printf '%s\n' 'Network isolation cannot be combined with the runtime plugin sandbox on this host.' >&2
  exit 1
fi
cargo build --locked -p transist-cli -p transist-admin -p transist-sandbox-launcher
cargo test --locked --test revised_authoring_document_gates --no-run
export TRANSIST_WALKTHROUGH_RUNTIME="$target/debug/transist"
export TRANSIST_WALKTHROUGH_ADMIN="$target/debug/transist-admin"
export TRANSIST_SANDBOX_LAUNCHER="$target/debug/transist-sandbox-launcher"
"${offline[@]}" cargo test --offline --locked --test revised_authoring_document_gates \
  gate_authorization_offline_cli_walkthrough -- --ignored
