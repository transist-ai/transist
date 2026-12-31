# Roadmap

Transist is a public beta for governed local workflow execution. This roadmap
sets the project's development direction toward `1.0.0`, guided by the
[Vision](VISION.md). The areas below describe intended outcomes without assigning
priorities, release versions, or delivery dates.

## Development Areas

- **Execution governance and isolation:** Give operators clear, enforceable
  control over what workloads can run and which files, data, and network
  destinations they can access.
- **Execution evidence and data sovereignty:** Help operators understand what
  ran and what external activity was recorded. Keep evidence useful while
  managing storage and protecting sensitive data.
- **Workload distribution and portability:** Make reviewed workflows and plugins
  easier to verify, install, and run across supported platforms, including offline.
- **Reliability and recovery:** Make execution and recovery predictable under
  interruptions, storage failures, and resource constraints.
- **Authoring and developer experience:** Make workflows and plugins easier to
  write, validate, and debug through clearer diagnostics and better editor support.

## Path to 1.0

The first stable release should provide documented public contracts for workflow
and plugin authoring, execution, recovery and replay, inspection, and the CLI.
Operators should have clear upgrade and migration guidance, with compatibility
and recovery verified across supported platforms.

Transist will preserve local execution authority, offline operation, and
explicit trust and authorization boundaries. See
[Compatibility and Stability](docs/public/reference/compatibility-and-stability.md)
for the versioning policy.

## Follow Progress

- [Releases](https://github.com/transist-ai/transist/releases) — published
  versions and upgrade guidance.
- [Changelog](CHANGELOG.md) — implemented changes, including unreleased work.
- [Known Limitations](docs/public/reference/known-limitations.md) — current
  limitations and design boundaries.
- [Issues](https://github.com/transist-ai/transist/issues) — proposals and
  tracked work.
