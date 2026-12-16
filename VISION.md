# Transist: Vision

> Become the most trustworthy runtime for AI and automation workloads at the edge.

## Why Transist Exists

Running beside a device brings automation closer to its data and tools. It does
not tell operators what code to trust, what that code may do, or why a run
failed. That gap matters when connectivity is unreliable and nobody can watch
each step.

Transist aims to close that gap for operators running automation on devices,
machines, and edge infrastructure.

## The Transist Approach

These are the outcomes the design should deliver. The questions show what an
operator should be able to ask; they are not a list of current controls.

| Differentiator | Intended outcome | Operator question |
| --- | --- | --- |
| Signed workloads | Prevent unauthorized or modified workloads from executing. | Which trusted key signed the exact workflow and plugins installed here? |
| Bounded authority | Reduce the risk of uncontrolled AI and automation actions. | Can a model recommendation cause an action outside my policy? |
| Execution evidence | Support investigations, accountability, recovery, and compliance. | After an interruption, can the operator tell what was approved, what actually ran, and what still needs attention? |
| Offline governance | Maintain execution controls under unreliable connectivity. | If this machine loses connectivity, which workflows can it still run under local policy? |
| Data sovereignty | Keep sensitive data within operator-defined processing, storage, and transfer boundaries. | Which data may leave this machine, where may it go, and what evidence stays here? |

Under **Bounded authority**, a workflow may ask a person whether it should
continue. The operator should control who may make that decision and what it
permits. A reviewer can approve a declared step without giving the workflow
new access.

## Core Ideas

- **Keep control local.** Keep orchestration, policy enforcement, authoritative
  history, inspection, and recovery on the machine that runs the workload. A
  workflow can declare a remote dependency, but it cannot use it while it is
  unavailable.
- **Make workflows explicit.** An authored workflow defines its steps and the
  conditions for moving between them. Automation can act independently within
  those steps. AI is optional: models, tools, and people supply inputs, not new
  permissions or hidden control flow.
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

## The Direction

Ask what trust gap a proposal closes and which outcome or edge deployment it
improves. Could an extension do the work instead? Will local control, inspection,
and recovery still work after a failure?

For example, a plugin can generate a report. The kernel should check whether
that action may run and record what happened. It should not decide what goes
in the report.
