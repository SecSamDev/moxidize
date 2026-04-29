---
applyTo: "**/*.{rs,toml,wxs}"
description: "Use when editing Rust source/manifests/installer metadata in the Moxidize workspace; preserve crate naming consistency and verify build-impacting changes."
---

# Rust Workspace Rules

- Preserve workspace conventions and existing module boundaries.
- If a crate package name changes, update all dependent manifest entries and Rust import paths in the same change.
- Keep product naming consistent:
  - package `moxidize-core` -> Rust crate `moxidize_core`
  - binaries/services `moxidize-agent`, `moxidize-server`, `moxidize-cli`
- For WiX edits, ensure product name, install directories, service names, and executable names align with generated binaries.
- Prefer minimal, behavior-preserving edits unless the request explicitly asks for refactors.
