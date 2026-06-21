# Moxidize Improvement Plan

> Tracked across sessions. Mark items `[x]` when completed.

---

## Current State Summary

The codebase has a working foundation: agents connect via WebSocket, receive tasks, execute actions, report results. The server orchestrates runs from YAML scenarios with role-based task routing (RunExecutor, VmSpawner, VersionDetector, ArtifactCollector). Variables and parameters support `${var}` interpolation. VM spawning exists but is minimal.

**Key gaps for the target use cases:**
- No `Builder` (CompilationServer) role; artifacts are pre-placed in `<cwd>/workspace/` on the server
- Scenario `files` list and `$installer` are hardcoded strings, not resolved per-lab
- VM spawning is fire-and-forget with a timeout; no capacity tracking or lifecycle management
- CLI assumes pre-loaded scenario files; no way to quickly trigger a scenario inline
- Agents pin to a single run; parallel scenarios only work with different agents

---

## Phase 1: Role System Formalization & Compilation Server

**Goal**: Add a `Builder` role so your workstation can push source to a compilation server that produces artifacts and makes them downloadable.

### Step 1.1: Extend `AgentRole` enum

- [ ] Add `Builder` variant to `AgentRole` in `common/src/api/agent.rs`
- [ ] Add `is_builder()` helper method
- [ ] Update `From<&str>` and `From<AgentRole> for &str` conversions
- [ ] Add `AgentCapabilities` fields: `build_commands: Vec<BuildCommand>`, `max_concurrent_builds: u32`

```rust
// common/src/api/agent.rs
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum AgentRole {
    #[default]
    #[serde(alias = "Tester")]
    RunExecutor,
    Builder,
    VmSpawner,
    VersionDetector,
    ArtifactCollector,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildCommand {
    pub id: String,
    pub command: String,
    pub output_artifact: String,
    pub tags: Vec<String>,
}
```

### Step 1.2: Add build task/message types

- [ ] Add `BuildResult` struct to `common/src/api/agent.rs`
- [ ] Add `BuildTask` struct to `common/src/api/agent.rs`
- [ ] Add `AgentRequest::BuildResult(BuildResult)` variant
- [ ] Add `AgentResponse::BuildTask(BuildTask)` variant

```rust
// common/src/api/agent.rs
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildTask {
    pub build_id: String,
    pub source_url: String,
    pub build_command: String,
    pub output_artifact: String,
    pub run_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildResult {
    pub build_id: String,
    pub artifact_name: String,
    pub success: bool,
    pub error_message: String,
}
```

### Step 1.3: Scenario `builds` section

- [ ] Add `TestScenario.builds: Vec<BuildConfig>` to `common/src/scenario.rs`
- [ ] Add `BuildConfig` struct with `name`, `source`, `build_command`, `output_artifact`, `builder_tags`

```yaml
# scenarios/example.yaml
builds:
  - name: "my-app"
    source: "https://github.com/org/repo#branch"
    build_command: "cargo build --release"
    output_artifact: "target/release/my-app.exe"
    builder_tags: ["windows-builder"]
```

```rust
// common/src/scenario.rs
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildConfig {
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source: String,
    pub build_command: String,
    pub output_artifact: String,
    #[serde(default)]
    pub builder_tags: Vec<String>,
}
```

### Step 1.4: Server build scheduling

- [ ] Add `ArtifactRegistry` to `Database` in `server/src/repository/memory.rs`
- [ ] Track artifact availability: `available_artifacts: BTreeMap<String, ArtifactEntry>`
- [ ] Add build task creation when scenario has `builds`
- [ ] Block `Download`/`Install` tasks until their dependent artifact is available

```rust
// server/src/repository/memory.rs
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ArtifactEntry {
    pub name: String,
    pub local_path: String,
    pub build_id: Option<String>,
    pub available: bool,
}

// Added to Database:
pub available_artifacts: BTreeMap<String, ArtifactEntry>,
```

### Step 1.5: Agent build action

- [ ] Create `agent/src/actions/build.rs`
- [ ] Implement generic shell command execution (similar to `spawn.rs`)
- [ ] Upload produced artifact via existing `_agent/file/{name}` endpoint
- [ ] Send `BuildResult` back to server

### Step 1.6: Builder role config

- [ ] Extend `RoleRuntimeConfig` with `build_commands: Vec<BuildCommand>`
- [ ] Add `AGENT_BUILDER_COMMANDS` env var parsing in `ProductionService::resolve_role_runtime_config`
- [ ] Add `AGENT_ROLE_PATTERNS` support for `Builder` role

---

## Phase 2: Parameterized Laboratories

**Goal**: Labs accept variables so the same scenario can run against different environments without duplicating YAML.

**Status**: Mostly implemented (Steps 2.1-2.4, 2.6-2.8 done; Step 2.5 partial; Step 2.9 tests pending)

### Step 2.1: Add `LaboratoryConfig` model

- [x] Add `LaboratoryConfig` and `LaboratoryAgentSlot` structs to `common/src/scenario.rs`
- [x] Add `laboratories: Vec<LaboratoryConfig>` field to `TestScenario`
- [x] Add `get_laboratory()` method to `TestScenario` for lab lookup
- [x] Ensure backward-compatible YAML deserialization (empty `laboratories` is valid)

```rust
// common/src/scenario.rs
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LaboratoryConfig {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default)]
    pub overrides: ScenarioParameters,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub variables: ScenarioVariables,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub agents: Vec<LaboratoryAgentSlot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaboratoryAgentSlot {
    #[serde(default)]
    pub role: AgentRole,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub os: Option<Os>,
    #[serde(default)]
    pub arch: Option<Arch>,
    #[serde(default)]
    pub required: bool,
}
```

### Step 2.2: Extend `CalculatedScenario` with lab context

- [x] Add `lab: Option<LaboratoryConfig>` and `lab_id: Option<String>` to `CalculatedScenario` in `server/src/domains/scenario.rs`
- [x] Refactor `From<&TestScenario>` to `CalculatedScenario::from_scenario(scenario, lab)` method
- [x] Add `merge_with()` method to `ScenarioParameters` and `ScenarioVariables` for overlay merging
- [x] Add `merge_parameters_with_lab()` and `merge_variables_with_lab()` to `TestScenario`
- [ ] Pre-resolve `${lab:key}` references from `LaboratoryConfig.files` into merged variables (see Step 2.5)

```rust
// server/src/domains/scenario.rs
impl CalculatedScenario {
    pub fn from_scenario(scenario: &TestScenario, lab: Option<&LaboratoryConfig>) -> Self {
        let merged_params = Self::merge_parameters(scenario, lab);
        let merged_vars = Self::merge_variables(scenario, lab);
        let file_map = lab.map(|l| l.files.clone()).unwrap_or_default();
        // Generate tasks using merged_params, merged_vars, file_map
    }

    fn merge_parameters(scenario: &TestScenario, lab: Option<&LaboratoryConfig>) -> ScenarioParameters {
        // Start from scenario.parameters
        // Overlay lab.overrides on top (lab overrides take precedence)
    }

    fn merge_variables(scenario: &TestScenario, lab: Option<&LaboratoryConfig>) -> ScenarioVariables {
        // Start from scenario.variables
        // Overlay lab.variables on top
        // Inject ${lab:key} from lab.files
    }
}
```

### Step 2.3: Update `ServerServices` trait and `ProductionService`

- [x] Add `start_scenario_with_lab(&self, scenario: String, lab_id: Option<String>) -> MoxidizeResult<String>` to `ServerServices`
- [x] Add `start_scenario_all_labs(&self, scenario: String) -> MoxidizeResult<Vec<String>>` to `ServerServices`
- [x] Implement in `ProductionService`: look up lab by ID, merge params/vars, create `ActiveRun` with lab context
- [x] Update `execute_testing_scenario` to call `start_scenario_with_lab` with `None` lab (backward compatible)
- [x] Update `build_calculated_scenario` to accept `lab_id: Option<&str>` parameter

### Step 2.4: Lab-aware task matching

- [x] Add `matches_agent_slot()` helper method in `ProductionService`
- [x] Update `matches_task_requirements` in `ProductionService` to accept `lab_agent_slots: &[LaboratoryAgentSlot]` parameter
- [x] Filter agents based on lab agent slots when present
- [x] Update all callers of `matches_task_requirements` to pass lab agent slots from `run.scenario.lab`
- [ ] When a task has a lab, only agents matching `LaboratoryAgentSlot` role/tags/os/arch can pick it up (done via `matches_agent_slot` filtering)

### Step 2.5: Variable interpolation for lab references

- [ ] In `CalculatedScenario::from_scenario`, before task generation, resolve all `${lab:key}` placeholders from lab file map into the merged `TestVariables`
- [ ] Example: `${lab:installer}` → resolves to `LaboratoryConfig.files["installer"]` value
- [x] Existing `${var}` interpolation works unchanged — lab values are just pre-injected as regular variables via `merge_variables_with_lab()`
- [ ] The `LaboratoryConfig.files` map is stored in `CalculatedScenario.lab` but `${lab:key}` resolution needs to be implemented in the variable interpolation layer

### Step 2.6: CLI support for lab selection

- [x] Add `--lab` flag to `StartScenario` command in `user/src/cli.rs`
- [x] Update `UserAction::StartScenario` to carry `StartScenario { id, lab }` struct in `common/src/api/user_actions.rs`
- [x] Add `UserAction::StartScenarioAllLabs(String)` for starting all labs in parallel
- [x] Add `UserActionResponse::StartScenarioAllLabs(MoxidizeResult<Vec<String>>)` response variant
- [x] Handle in `server/src/actors/user.rs`

### Step 2.7: Update scenario YAML example

- [x] Add `laboratories` section to `scenarios/basic_scenario.yaml` with `staging` and `production` examples

```yaml
laboratories:
  - id: staging
    description: "Staging lab on Windows 11"
    overrides:
      app_version: "1.2.0-staging"
      windows:
        service_name: superprogram
        install_parameters:
          SERVER: staging.internal:443
          API_KEY: staging-key
    variables:
      windows:
        application_folder: C:\Program Files\program-staging
    files:
      installer: "Superprogram staging.exe"
    agents:
      - role: RunExecutor
        os: Windows
        tags: ["staging"]
        required: true

  - id: production
    description: "Production lab"
    overrides:
      app_version: "1.2.0"
      windows:
        service_name: superprogram
        install_parameters:
          SERVER: prod.internal:443
          API_KEY: prod-key
    files:
      installer: "Superprogram file.exe"
    agents:
      - role: RunExecutor
        os: Windows
        tags: ["production"]
        required: true
```

### Step 2.8: Update `ActiveRun` and `Database` for lab tracking

- [x] Lab context is stored in `CalculatedScenario` which is part of `ActiveRun.scenario`
- [x] The `lab_id` and `lab` fields in `CalculatedScenario` are persisted via the `ActiveRun` serialization
- [ ] Persist lab context in run so task scheduling respects it across restarts (done implicitly via `CalculatedScenario` serialization)

### Step 2.9: Unit tests

- [ ] Parse YAML with `laboratories` section in `common/src/scenario.rs`
- [ ] Verify parameter/variable override merging precedence via `merge_with()` methods
- [ ] Verify `${lab:installer}` resolution
- [ ] `CalculatedScenario::from_scenario` with no lab (backward compatibility)
- [ ] `CalculatedScenario::from_scenario` with lab overrides
- [ ] Lab agent slot filtering in `matches_task_requirements`
- [ ] Start scenario with lab → verify tasks have correct merged parameters
- [ ] Start scenario without lab → verify backward compatibility

---

## Phase 3: VM Lifecycle & Capacity Management

**Goal**: The server tracks VM capacity and provisions/deprovisions VMs intelligently using an abstract hypervisor interface.

### Step 3.1: Extend `AgentCapabilities` for capacity

- [ ] Add `max_concurrent_vms: u32` and `available_capacity: u32` to `AgentCapabilities`

```rust
// common/src/api/agent.rs
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default)]
    pub vm_templates: Vec<VmTemplate>,
    #[serde(default)]
    pub max_concurrent_vms: u32,
    #[serde(default)]
    pub available_capacity: u32,
}
```

### Step 3.2: VM status reporting

- [ ] Add `VmStatusReport` and `VmDeprovisionRequest` structs
- [ ] Add `AgentRequest::VmStatus(VmStatusReport)` variant
- [ ] Add `AgentResponse::VmDeprovision(VmDeprovisionRequest)` variant

```rust
// common/src/api/agent.rs
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmStatusReport {
    pub active_vms: Vec<ActiveVm>,
    pub max_capacity: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveVm {
    pub vm_id: String,
    pub template_id: String,
    pub agent_id: Option<String>,
    pub status: VmStatus,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum VmStatus {
    #[default]
    Starting,
    Ready,
    Stopping,
    Failed,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmDeprovisionRequest {
    pub vm_id: String,
}
```

### Step 3.3: Server VM pool tracking

- [ ] Add `vm_pool: BTreeMap<String, VmSpawnerState>` to `Database`
- [ ] `VmSpawnerState` tracks `max_capacity`, `active_vms`, `provision_queue`

```rust
// server/src/repository/memory.rs
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct VmSpawnerState {
    pub spawner_id: String,
    pub max_capacity: u32,
    pub active_vms: Vec<ActiveVm>,
    pub provision_queue: VecDeque<PendingProvision>,
}
```

### Step 3.4: Abstract hypervisor interface

- [ ] Create `agent/src/hypervisor/mod.rs` with `Hypervisor` trait
- [ ] Create `agent/src/hypervisor/hyperv.rs` for Hyper-V (Windows)
- [ ] Create `agent/src/hypervisor/libvirt.rs` for KVM/libvirt (Linux)

```rust
// agent/src/hypervisor/mod.rs
pub trait Hypervisor {
    fn list_vms(&self) -> Result<Vec<VmInfo>>;
    fn provision(&self, template: &VmTemplateConfig) -> Result<VmInfo>;
    fn deprovision(&self, vm_id: &str) -> Result<()>;
    fn vm_status(&self, vm_id: &str) -> Result<VmStatus>;
    fn available_capacity(&self) -> u32;
}

#[derive(Clone, Debug)]
pub struct VmInfo {
    pub id: String,
    pub name: String,
    pub template_id: String,
    pub status: VmStatus,
    pub ip_address: Option<String>,
}
```

### Step 3.5: Smart VM provisioning in ProductionService

- [ ] Update `maybe_spawn_for_waiting_task` to check spawner capacity before dispatching
- [ ] After dependent tasks complete, send `VmDeprovision` to the spawner
- [ ] Handle `VmStatus` reports from spawners and update `vm_pool`
- [ ] Queue tasks when no capacity is available (instead of timeout-based failure)

### Step 3.6: VM requirements in scenario YAML

- [ ] Add `vm_requirements` to `SceneExecutionRequirements`

```yaml
scenes:
  - name: "Test on fresh Windows 11"
    execution:
      requires_fresh_machine: true
      vm_requirements:
        template: "win11-x64"
        min_ram_gb: 8
        min_cpu_cores: 2
```

### Step 3.7: Agent VmSpawner enhancements

- [ ] Refactor `agent/src/actions/spawn.rs` to use the `Hypervisor` trait
- [ ] Report VM status back to server after provision/deprovision
- [ ] Track VMs in a local state file for reconciliation after restart
- [ ] Support graceful deprovisioning via `VmDeprovisionRequest`

---

## Phase 4: Quick Scenario Triggering (Low Boilerplate)

**Goal**: Trigger a scenario with minimal effort from the CLI or API.

### Step 4.1: CLI `run` command

- [ ] Add `Commands::Run` variant to `user/src/cli.rs`

```rust
Commands::Run {
    #[arg(long)]
    id: Option<String>,
    #[arg(long)]
    inline: Option<String>,
    #[arg(long)]
    lab: Option<String>,
    #[arg(long)]
    params: Vec<String>,  // key=value pairs
    #[arg(long)]
    vars: Vec<String>,     // key=value pairs
    #[arg(long)]
    targets: Option<String>,
}
```

### Step 4.2: `QuickRunConfig` message type

- [ ] Add `UserAction::QuickRun(QuickRunConfig)` to `common/src/api/user_actions.rs`
- [ ] Add `UserActionResponse::QuickRunStarted(String)` variant

```rust
// common/src/api/user_actions.rs
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuickRunConfig {
    pub scenario_id: Option<String>,
    pub inline_scenario: Option<String>,
    pub lab: Option<String>,
    pub parameter_overrides: BTreeMap<String, TestParameter>,
    pub variable_overrides: BTreeMap<String, String>,
    pub target_overrides: Option<String>,
}
```

### Step 4.3: Server `quick_run` implementation

- [ ] Add `quick_run(&self, config: QuickRunConfig) -> MoxidizeResult<String>` to `ServerServices`
- [ ] Parse inline YAML or load existing scenario by ID
- [ ] Apply parameter/variable overrides
- [ ] Merge lab config if specified
- [ ] Start the run immediately

### Step 4.4: REST endpoint for programmatic quick-runs

- [ ] Add `POST /_user/run` endpoint in `server/src/controllers/user.rs`
- [ ] Accept JSON `QuickRunConfig` body
- [ ] Return run ID

### Step 4.5: Inline scenario syntax

- [ ] Support comma-separated action lists in `--scene` flag:

```
moxidize-cli run --scene "Install,StartService,Uninstall" --installer my-app.msi
```

This creates a minimal scenario with one scene containing those phases.

---

## Phase 5: Parallel Scenario Execution

**Goal**: Run multiple scenarios simultaneously with proper agent assignment.

### Step 5.1: Multi-run agent participation

- [ ] Replace `agent_run: BTreeMap<String, String>` (one run per agent) with `agent_runs: BTreeMap<String, BTreeSet<String>>` (multiple runs per agent)
- [ ] Update all `agent_run` lookups in `ProductionService` to use `agent_runs`
- [ ] Tasks from higher-priority runs are scheduled first

### Step 5.2: Run priority

- [ ] Add `priority: u32` to `ActiveRun`
- [ ] `get_next_task_for_agent` sorts candidate runs by priority (descending)
- [ ] CLI flag: `--priority` on `start-scenario`

### Step 5.3: Concurrent run isolation

- [ ] Verify `scene_agents`, `reserved_tasks`, `pending_spawns` are per-run (already done)
- [ ] Verify `maybe_spawn_for_waiting_task` doesn't cross-contaminate between runs
- [ ] Add per-run artifact namespacing to prevent collisions

### Step 5.4: CLI parallel invocation

- [ ] Support multiple `--lab` flags for parallel lab execution:

```
moxidize-cli run --id my-scenario --lab staging --lab production
```

- [ ] Add `UserAction::StartScenarioAllLabs(String)` that starts all labs from a scenario

---

## Phase 6: Architecture Polish

These are cross-cutting improvements needed throughout.

### Step 6.1: Artifact catalog

- [ ] Replace "dump files in `workspace/`" with `ArtifactRegistry` in `Database`
- [ ] Maps `(build_id, lab_id) → local_path`
- [ ] Agents download via `/_agent/artifact/{artifact_id}` instead of raw filename
- [ ] Implement `Download` action properly (currently a no-op stub)

### Step 6.2: Connection resilience

- [ ] Agent reconnection with run state recovery
- [ ] Server-side cleanup of stale agent assignments after timeout
- [ ] Heartbeat-based agent liveness detection

### Step 6.3: Server persistence

- [ ] Snapshot run state on task completion (not just on graceful shutdown)
- [ ] Hot-reload `scenarios/` directory for changes without restart
- [ ] Consider SQLite backend for production workloads

### Step 6.4: Authentication improvements

- [ ] Separate auth flows for Builder, VmSpawner, and RunExecutor roles
- [ ] Role-specific token validation in `server/src/controllers/agent.rs`
- [ ] API key support for CI/CD integration (programmatic quick-runs)

---

## Dependencies Between Phases

```
Phase 4 (Quick Trigger) ─────────────────────┐
       │                                       │
Phase 2 (Param Labs) ─────────────────────────┤
       │                                       │
       ├──→ Phase 1 (Compilation Server)       │
       │         (uses lab-scoped artifacts)    │
       │                                       │
       ├──→ Phase 5 (Parallel Execution)        │
       │         (labs need concurrent runs)   │
       │                                       │
       └──→ Phase 3 (VM Capacity)             │
                 (capacity across runs)         │
                                                 │
Phase 6 (Polish) ← ongoing ←──────────────────┘
```

## Recommended Implementation Order

1. **Phase 4** (Quick Triggering) — Lowest effort, highest UX payoff
2. **Phase 2** (Parameterized Labs) — Unblocks everything else
3. **Phase 1** (Compilation Server) — Depends on Phase 2 for artifact resolution
4. **Phase 5** (Parallel Execution) — Depends on Phase 2 for lab isolation
5. **Phase 3** (VM Capacity) — Depends on Phase 5 for multi-run scheduling
6. **Phase 6** (Polish) — Ongoing throughout

## Build System Context

- Compilation Server role uses generic shell commands (build_command field)
- VmSpawner supports both Hyper-V and libvirt/KVM via abstract interface
- All roles use the same auth token mechanism initially; role-specific auth comes in Phase 6