# 08 -- Manual Gate

## Purpose

Show a minimal workflow that blocks on a manual gate, then continues after approval.

## Prerequisites

- released `transist` CLI on your `PATH`
- run commands from the demo bundle root or source checkout root that contains `plugins/shell` and this workflow directory
- bundled `shell` plugin from the demo bundle or runtime source checkout
- `transist home init --mode standalone`
- `transist plugins install --path plugins/shell/plugin.yaml`

## Workflow

Install [`workflow.yaml`](workflow.yaml) and pass a dedicated workspace directory:

```bash
workspace="$(mktemp -d)"
transist workflows install --path workflows/demos/getting_started/08_manual_gate/workflow.yaml --approve
run_id=manual-gate-demo
transist workflows run demo_08_manual_gate@0.1.0 --run-ref "$run_id" --input "repo_path=$workspace"
```

The workflow uses this directory with read-only access. You can submit feedback
from another directory using the same runtime home.

## Expected Result

The run blocks at `review-gate` after `pre_gate` runs. Approving the gate lets `post_gate` run and the workflow finishes successfully.

Inspect `transist runs status "$run_id"` using your run ID. If you choose to approve,
copy the suggested command. In a script with `jq`, capture the ID for this visit once:

```bash
review_id=$(transist --format json runs gate review-id "$run_id" | jq -er .review_id)
transist runs gate approve "$run_id" review-gate --review-id "$review_id"
```

Keep `review_id` when retrying the submission. A new review requires a new decision.

## Capability Demonstrated

Manual gate control with a deterministic before/after path in one workflow.
