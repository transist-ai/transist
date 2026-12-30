# Transist: Vision

**Vision:** Make AI-assisted automation predictable, controlled and inspectable.

**Mission:** Help teams define what AI can influence, enforce permissions where work runs, and inspect and recover workflows.

## Why Transist Exists

When a model recommends a change to a live system, which actions can follow?
Who can approve them? How do you recover if the work stops halfway?

Transist is an open-source runtime that governs explicit workflows. The
workflow defines the possible paths. The runtime checks permissions locally
and records what happened so operators can inspect and recover the run.

The same controls apply on workstations, servers and edge devices. A
workflow can run offline when all its dependencies are local.

## What Operators Should Be Able to Trust

These five goals guide the design of Transist.

| Property | Intended outcome | Operator question |
| --- | --- | --- |
| Signed workloads | Verify workflow and plugin signatures against trusted keys in governed mode. | Which trusted key signed the exact workflow and plugins installed here? |
| Bounded authority | Check requested actions and resources against local policy. | Can a model recommendation cause an action outside my policy? |
| Execution evidence | Help operators investigate failures and recover interrupted work. | What was approved, what ran and what still needs attention? |
| Offline governance | Maintain execution controls under unreliable connectivity. | If this machine loses connectivity, which workflows can it still run under local policy? |
| Data sovereignty | Keep sensitive data within operator-defined processing, storage, and transfer boundaries. | Which data may leave this machine, where may it go, and what evidence stays here? |

## Design Principles

> AI can be unpredictable. The process that acts on its decisions should be predictable, controlled and inspectable.

- **Keep control local.** Keep orchestration, policy enforcement, authoritative
  history, inspection, and recovery on the machine that runs the workload. A
  workflow can declare a remote dependency, but it cannot use it while it is
  unavailable.
- **Make workflows explicit.** Define the steps, conditions and recovery
  rules. Model responses and tool results can vary. AI is optional.
- **Limit authority.** Trusting a package and approving a step are separate
  decisions. Neither grants the workflow new permissions.
- **Keep the kernel small.** The kernel is the protected core that makes
  essential execution, trust enforcement, and recovery decisions. Put other work
  in workflows, plugins, adapters, or host tools. Keep key creation and signing
  separate from runtime verification.
- **Record enough to recover.** Operators should be able to inspect what ran and
  decide what to do next. Keep evidence under explicit retention and redaction
  rules. Do not record secrets for completeness.

## Open by Design

Operators should be able to inspect, build, audit, and run Transist independently.
No hosted service should be required for local operation. Versioned integration
and evidence contracts should let operators build extensions and inspect results
with their own tools. An exported copy of the record does not become execution
authority; the local run history remains authoritative.

## What Transist Is Not

Transist is not an agent framework, a model inference engine, an over-the-air
(OTA) update system, or a general device manager. An explicit workflow can call
an agent, use a model, or ask a device management tool to do work without taking
over planning, inference, software delivery, or device management.

## How We Evaluate Changes

Which workflow decision does the proposal make clearer or easier to enforce?
Could an extension do the work instead? Will local control, inspection and
recovery still work after a failure?

For example, a plugin can generate a report. The kernel should check whether
that action may run and record what happened. It should not decide what goes
in the report.
