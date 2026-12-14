# Gate Authorization Adoption

## Manual gate migration

Governed sign-off requires a signed decision. Feedback uses the direct commands
in every home mode. Replace `with.verified_authorization` with an explicit gate
kind in each reviewed definition. Feedback decisions must retain the ID from the
review shown to the operator: `--review-id` for plain feedback or
`--review-request-id` for document feedback. The
[two-machine example](../public/handbook/03-inspection-and-recovery/03-manual-gates.md#offline-review-on-two-machines)
shows the operator sequence for sign-off.

Register dedicated public approver keys and grant each permitted outcome for
the exact pinned workflow version and gate. Workload trust does not grant
approval authority. Keep private keys on the signing machine.

For bulk administration, select `--all-signoffs` within the installed version
and `--decision` for one outcome or `--all-decisions` for both. The registry still
stores exact grants, including for nested modules.

## Existing homes and recovery

The new runtime does not re-enter old runs or reissue requests for old waits.
Preserve the old home and its matching binary. Install reviewed definitions and
start a fresh run in a compatible new home. Old decisions and receipts remain
inspectable. Restoring a home does not undo external work.

## Inspection

Local gate history shows verified signers and exact grants. The offline
verifier works after a key is removed. Managed inspection producers can request
the [status-only projection](../public/reference/compatibility-and-stability.md#gate-authorization-wire-formats).
The signature proves key control, not human presence or trusted signing time.
