# Transist: Vision

> Become the most trustworthy runtime for AI and automation workloads at the edge.

## Why Transist Exists

AI and automation are moving closer to the machines, devices, and data they
act on. These systems may operate without reliable connectivity or continuous
human supervision.

Running locally brings tools closer to the work. It does not tell operators
which code to trust.

Operators still need to decide what may run, what it may access, and who can
authorize consequential actions. When something goes wrong, they need evidence
of what happened.

Transist exists to make those decisions explicit and enforce them where the
work runs.

## What Operators Should Be Able to Trust

These five goals guide the design of Transist.

| Property | Intended outcome | Operator question |
| --- | --- | --- |
| Signed workloads | Prevent unauthorized or modified workloads from executing. | Which trusted key signed the exact workflow and plugins installed here? |
| Bounded authority | Reduce the risk of uncontrolled AI and automation actions. | Can a model recommendation cause an action outside my policy? |
| Execution evidence | Support investigations, accountability, recovery, and compliance. | After an interruption, can the operator tell what was approved, what actually ran, and what still needs attention? |
| Offline governance | Maintain execution controls under unreliable connectivity. | If this machine loses connectivity, which workflows can it still run under local policy? |
| Data sovereignty | Keep sensitive data within operator-defined processing, storage, and transfer boundaries. | Which data may leave this machine, where may it go, and what evidence stays here? |

## Design Principles

- **Keep control local.** Keep orchestration, policy enforcement, authoritative
  history, inspection, and recovery on the machine that runs the workload. A
  workflow can declare a remote dependency, but it cannot use it while it is
  unavailable.
- **Make workflows explicit.** An authored workflow defines its steps and the
  conditions for moving between them. Automation can act independently within
  those steps. AI is optional.
- **Limit authority.** Models and tools can recommend actions. Operators
  decide who may approve them. A reviewer can let a declared step proceed
  without giving the workflow new permissions.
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

Ask what trust gap a proposal closes and which outcome or edge deployment it
improves. Could an extension do the work instead? Will local control, inspection,
and recovery still work after a failure?

For example, a plugin can generate a report. The kernel should check whether
that action may run and record what happened. It should not decide what goes
in the report.
