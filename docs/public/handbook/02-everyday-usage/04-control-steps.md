# Managing Flow (Control Steps)

While **Invoke** steps do the work, **Control** steps manage *how* that work happens. They allow Transist to handle logic like waiting for humans, looping over items, or stopping a run early.

## Common Control Primitives

Common control steps include:

1. **`control.noop`**: Does nothing on its own, but acts as a container for logic like `if` and `loop`.
2. **`control.finish`**: Explicitly stops the workflow.
3. **`control.gate.manual`**: Pauses the workflow and waits for a human decision.
4. **`control.gate.signoff`**: Requires a signed approval or rejection in governed mode. Standalone and development modes record a skip.

## Manual Gates (Waiting for Humans)

Use a manual gate to ask for feedback on work so far. Use a governed sign-off when deployment requires verified authorization.

```yaml
- id: security_review
  control: control.gate.manual
  with:
    gate_id: prod-deployment
    operator_guidance:
      conditions:
        items:
          - "Check the generated report for any security warnings."
      decisions:
        approve: "Everything looks good, proceed to deploy."
        request_changes: "Something is wrong, go back to the beginning."
        reject: "Stop the run immediately."
      inspect:
        label: "Security Report"
        paths:
          - "reports/security_check.md"
```

### How it works at runtime

1. The workflow runs until it reaches the gate.
2. The run becomes **Blocked**.
3. An operator reviews the output and copies a decision command from `transist runs status <run-id>`.
4. The workflow records the outcome. An actor is optional; requesting changes requires an explicit comment.

Typical commands:

- `transist runs gate approve <run-id> --review-id <review-id>`
- `transist runs gate reject <run-id> --review-id <review-id>`
- `transist runs gate request-changes <run-id> --review-id <review-id> --reason "Needs another pass"`

## The Role of Noops

At first glance, a `noop` step might seem useless. However, in Transist, it's the required "anchor" for more complex logic. If you want to use an `if` condition or a `loop`, you must attach it to a `control.noop` step.

## Accountability

The run records the decision. A feedback actor, if supplied, is self-reported. See [Feedback and Sign-off Gates](../03-inspection-and-recovery/03-manual-gates.md) for verified decisions.

---

### Related

- [Workflow Patterns Cookbook](../../guides/authoring/workflow-patterns-cookbook.md)
- [Inspecting Runs, Artifacts, Evidence, and Events](../../guides/inspection/inspecting-runs-artifacts-evidence-and-events.md)
- [Workflow Schema Reference](../../reference/workflow-schema.md)

**Navigation:**

- Previous: [Calling Tools (Invoke Steps)](03-invoke-steps.md)
- Next: [Guards and Branching](05-guards-and-branching.md)
