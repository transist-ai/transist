# Roadmap

Transist is a public beta for governed local workflow execution. This roadmap
sets the project's development direction toward `1.0.0`, guided by the
[Vision](VISION.md).

## Release Outlook

The milestones after `0.3.0` are tentative. Scope and sequence may change as
we learn from deployments. The table sets direction without promising dates
or individual features.

| Milestone | Theme | Intended outcome |
| --- | --- | --- |
| [`0.3.0`](https://github.com/transist-ai/transist/releases/tag/v0.3.0) (released) | Enforcement and execution evidence | Limit where local actions can connect. Inspect current and recorded policy and external dispatches across the run tree. |
| `0.4.0` | Workload isolation and data sovereignty | Strengthen host access boundaries, starting with filesystem read isolation on macOS. |
| `0.5.0` | Plugin distribution and portability | Make reviewed workflows and plugins easier to verify, distribute, and install, including offline. |
| `0.6.0` | Recovery and operational resilience | Improve recovery after interruptions and storage failures. Make execution evidence more efficient to store on edge devices. |
| `0.7.0` | Authoring and developer experience | Make workflows and plugins easier to write, validate, and debug. |
| `0.8.0–0.9.0` | Contract stabilization | Validate upgrades and compatibility. Establish recovery and performance baselines. |
| `1.0.0` | Stable runtime | Establish the first long-term compatibility guarantees and publish migration guidance. |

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
