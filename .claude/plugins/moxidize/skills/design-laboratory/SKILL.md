---
name: design-laboratory
description: This skill should be used when the user asks to "design a laboratory",
  "create a lab", "add a lab to my scenario", "set up a testing environment",
  "configure a lab for staging/production", "define agent requirements for a lab",
  "add a laboratory block to my scenario YAML", or "help me write a lab configuration".
  Provides step-by-step guidance for authoring valid moxidize laboratory configurations
  including parameters, variables, agent slots, and file mappings.
version: 0.1.0
---

# Design a Moxidize Laboratory

A **laboratory** is a named, parameterized environment within a moxidize scenario. It lets the same set of scenes run against different deployment targets — staging, production, regional variants, or OS configurations — by overriding parameters, variables, and file bindings and declaring which agents are needed.

Labs live under the `laboratories:` key of a scenario YAML and are selected at run time by the operator or trigger rules.

For a complete annotated example, read `examples/laboratory.yaml`.

---

## Step 1 — Identify the environment

Gather the following before writing any YAML:

| Question | Maps to |
|----------|---------|
| What is the short, unique name for this environment? | `id:` |
| What human-readable description explains its purpose? | `description:` |
| Which OS does this lab primarily target? | `agents[].os` and `overrides.windows/linux` section |
| What differs from the global scenario parameters? | `overrides:` |
| Which variables need different values here? | `variables:` |
| Are there environment-specific installer files or artifacts? | `files:` |
| How many agent slots are required, and are any optional? | `agents:` list |

---

## Step 2 — Define agent slots

Each lab declares the agents it needs under `agents:`. An agent slot specifies matching criteria; the scheduler assigns real agents that satisfy them.

```yaml
agents:
  - role: RunExecutor        # logical role name (arbitrary string)
    os: Windows              # Windows | Linux
    arch: X64                # X86 | X64 | ARM64 | ARM (optional)
    tags: ["staging"]        # any labels the real agent must carry (optional)
    required: true           # false = optional slot, true = lab cannot run without it
```

Both single-value and array forms are accepted:

```yaml
os: Windows              # single value
arch: [X64, X86]         # array — agent may be either architecture
tags: staging            # single tag (no brackets needed)
tags: ["staging", "gpu"] # multiple tags — agent must have ALL of them
```

Rules:
- Omit `arch` to match any architecture.
- Omit `tags` to match any tag set.
- Set `required: false` (or omit it — default is `false`) for optional slots such as a secondary monitoring agent.
- Role names are free-form strings; they are used only for logging and display.

---

## Step 3 — Configure overrides

`overrides:` replaces the global `parameters:` for this lab. Structure it the same way as the top-level `parameters:` block.

```yaml
overrides:
  app_version: "1.2.0-staging"      # global parameter, any platform
  windows:                           # Windows-specific section
    $installer: Setup-staging.msi   # reserved: installer file name
    $service: myapp                 # reserved: service name
    install_parameters:             # nested object of arbitrary key/value pairs
      SERVER: staging.internal:443
      API_KEY: staging-key-abc
    application_folders:            # array of paths to manage
      - C:\Program Files\myapp
      - C:\ProgramData\myapp
  linux:                            # Linux-specific section
    $installer: myapp-staging.deb
    $service: myapp
    install_parameters:
      SERVER: staging.internal:443
```

Reserved parameter names (must use the `$` prefix):

| Name | Purpose |
|------|---------|
| `$installer` | Installer file or package name |
| `$service` | System service name |
| `$timeout` | Phase timeout duration (`"30s"`, `"2m"`) |
| `$network_interface` | NIC name for network disruption (optional) |
| `$network_mode` | Disruption mode: `disable` or `firewall` |

For the full list of parameter value types (Bool, U64, F64, Obj, Vec, etc.), read `references/parameters.md`.

---

## Step 4 — Configure variables

`variables:` overrides or extends the global `variables:` for this lab. Variables are referenced in parameter strings as `${variable_name}`.

```yaml
variables:
  env_name: staging                  # global (platform-independent)
  windows:
    app_folder: C:\Program Files\myapp-staging
    log_dir: C:\ProgramData\myapp\logs
  linux:
    app_folder: /opt/myapp-staging
    log_dir: /var/log/myapp
```

Built-in variables (always available, cannot be overridden):

| Variable | Value |
|----------|-------|
| `${os}` | `Windows` or `Linux` |
| `${arch}` | `X86`, `X64`, `ARM64`, etc. |
| `${hostname}` | Machine hostname |

Lab file mappings (defined in Step 5) are automatically exposed as `${lab:key}`, for example `${lab:installer}`.

---

## Step 5 — Map files

`files:` binds logical keys to environment-specific file paths or artifact names. These bindings make the lab portable — the same action can reference `${lab:installer}` regardless of which lab is active.

```yaml
files:
  installer: SuperprogramFile-staging.msi
  config: config-staging.json
```

In parameter values, reference them with `${lab:installer}` or `${lab:config}`.

---

## Step 6 — Produce the YAML block

Assemble the collected information into one entry under `laboratories:`:

```yaml
laboratories:
  - id: staging
    description: Staging environment — Windows 11, staging endpoints
    overrides:
      app_version: "1.2.0-staging"
      windows:
        $installer: Setup-staging.msi
        $service: myapp
        install_parameters:
          SERVER: staging.internal:443
          API_KEY: stg-abc123
      linux:
        $installer: myapp-staging.deb
        $service: myapp
        install_parameters:
          SERVER: staging.internal:443
    variables:
      windows:
        app_folder: C:\Program Files\myapp
      linux:
        app_folder: /opt/myapp
    files:
      installer: Setup-staging.msi
    agents:
      - role: RunExecutor
        os: Windows
        tags: ["staging"]
        required: true
```

Add multiple entries to the `laboratories:` list to cover additional environments (production, QA, regional, etc.).

---

## Validation checklist

Before committing the lab configuration:

- `id` is unique across all entries in `laboratories:`
- Every `required: true` agent slot has matching real agents registered in the moxidize server
- Reserved parameters (`$installer`, `$service`, etc.) use the `$` prefix — without it they are treated as arbitrary keys
- OS section keys are lowercase: `windows:` and `linux:` (not `Windows:`)
- Variable interpolation uses `${name}` — curly braces are required
- `overrides:` keys match the same structure expected by the actions used in scenes
- File keys in `files:` are referenced as `${lab:key}` in parameter strings, not `${key}`

---

## Supporting references

- `references/actions.md` — complete catalog of built-in action types available in scenes
- `references/parameters.md` — parameter value types, reserved names, and OS-split patterns
- `examples/laboratory.yaml` — fully annotated two-lab example (staging + production)
