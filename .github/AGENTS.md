# Agents Guide for Moxidize

This repository uses the default coding agent with repo-scoped guidance.

## Task Routing
- Rust runtime/domain changes: edit crate-local source under `agent/src`, `server/src`, `common/src`, `user/src`.
- Build/release changes: edit `xtask/src` and relevant manifests.
- Installer/service identity changes: edit `agent/wix/main.wxs` and corresponding build expectations.
- Documentation and onboarding: edit `README.md` and roadmap/docs as needed.

## How It Works
- Scenario files are defined with the shared models in `common/src/scenario.rs`. The server loads them, then expands scenes, preparation steps, and phases into executable agent tasks.
- The main server orchestration lives in `server/src/services/production.rs`. This is the first place to inspect when work involves task assignment, run lifecycle, version-triggered execution, spawn flow, or result state transitions.
- Active runtime state is coordinated through `server/src/repository/memory.rs`. That repository tracks connected agents, loaded scenarios, active runs, reserved tasks, pending spawns, and version-trigger queues, and it persists those documents to disk.
- Connected agents run a poll-execute-report loop in `agent/src/stopper.rs`. They receive protocol messages, persist the current task locally, execute the action implementation, and send task completion plus logs back to the server.
- Shared transport and execution contracts live in `common/`. Use `common/src/api/agent.rs` for the agent or server message protocol, `common/src/tasks.rs` for task/result payloads, and `common/src/action/` for the executable action vocabulary.

## Architecture Landmarks
- Edit `server/src/services/production.rs` when changing scheduling rules, run creation, trigger handling, spawn behavior, or task-to-agent matching.
- Edit `server/src/repository/memory.rs` when changing persisted server state, active run bookkeeping, or how agent/run mappings are stored.
- Edit `server/src/actors/agent.rs` or `server/src/actors/user.rs` when changing websocket message handling, subscriptions, or command dispatch from agents or the CLI.
- Edit `agent/src/stopper.rs` when changing the agent lifecycle, reconnect behavior, task polling cadence, or when task completion is reported.
- Edit `agent/src/actions/mod.rs` and the relevant `agent/src/actions/**` module when adding or changing host-side task execution.
- Edit `common/src/scenario.rs`, `common/src/tasks.rs`, and `common/src/api/agent.rs` when changing shared scenario structure, task/result schemas, or protocol messages. Keep server and agent changes aligned in the same patch.

## High-Value Checks After Changes
1. `cargo check --workspace`
2. Verify crate import paths if package names changed (for example `moxidize_core`).
3. Verify installer strings and service/binary names remain synchronized.
4. Run a residual grep for legacy names before finalizing rename work.

## Safety Notes
- Never edit generated `target/` artifacts.
- Keep rename migrations atomic: manifests, imports, installer metadata, and docs must move together.
