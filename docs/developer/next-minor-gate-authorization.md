# Next minor release notes draft: Verified Gate Authorization

## Manual gate migration

Governed homes and trusted runs now require a signed decision. Replace
`runs gate approve --actor …` and the equivalent reject and request-changes
commands with request export, offline signing, and signed submission. The
[two-machine example](../public/handbook/03-inspection-and-recovery/03-manual-gates.md#offline-review-on-two-machines)
shows the new operator sequence. Unverified standalone gates keep the old flow.

Register dedicated public approver keys and grant each permitted outcome for
the exact pinned workflow version and gate. Workload trust does not grant
approval authority. Keep private keys on the signing machine.

## Existing homes and recovery

An old unsigned active decision cannot resolve a gate that now requires
verification. Export a fresh request only when the runtime can verify the old
wait and its review binding. Otherwise preserve the old home and start a fresh
reviewed run in a compatible new home. Completed decisions remain inspectable
as self-asserted. Keep the pre-upgrade home and matching binary together for
inspection. Do not downgrade an upgraded home or reuse a restored waiting home
as an independent installation. Restoring a home does not undo external work.

## Inspection

Local gate history shows verified signers and exact grants. The offline
verifier works after a key is removed. Managed inspection producers can request
the [status-only projection](../public/reference/compatibility-and-stability.md#gate-authorization-wire-formats-next-minor).
The signature proves key control, not human presence or trusted signing time.
