# Parameters & Variables Reference

Complete reference for the moxidize parameter and variable system used in scenario and laboratory configurations.

---

## Parameter Value Types

All parameter values are typed. The YAML deserializer infers the type automatically.

| Type | YAML example | Notes |
|------|-------------|-------|
| `Text` | `"hello"` or `hello` | Quoted or unquoted string |
| `Bool` | `true` / `false` | Lowercase only |
| `U64` | `42` | Non-negative integer |
| `I64` | `-10` | Signed integer |
| `F64` | `3.14` | Floating-point |
| `Obj` | `{ key: value, ... }` | Nested map (any depth) |
| `Vec` | `["a", "b"]` | Ordered list of any type |
| `Null` | `~` or `null` | Explicit null |

Mixed-type arrays and nested objects are supported:

```yaml
parameters:
  windows:
    install_parameters:
      PORT: 443           # U64
      DEBUG: false        # Bool
      TAGS: ["a", "b"]   # Vec<Text>
      nested:
        deep_key: value   # Obj > Text
```

---

## OS-Split Pattern

Parameters and variables are split into platform-specific sections. At runtime, the agent selects the section matching its OS and merges it with any global (top-level) keys.

```yaml
parameters:
  # Global — applies to all platforms unless overridden
  app_version: "2.0.0"
  timeout_seconds: 30

  # Windows-only overrides
  windows:
    $installer: Setup.msi
    $service: myapp
    install_parameters:
      DATA_DIR: C:\ProgramData\myapp

  # Linux-only overrides
  linux:
    $installer: myapp.deb
    $service: myapp
    install_parameters:
      DATA_DIR: /var/lib/myapp
```

Section key names:
- `windows:` — matches agents running Windows (any version)
- `linux:` — matches agents running Linux (any distribution)

Global keys are always resolved first; OS-section keys take precedence when present.

---

## Reserved Parameter Names

Reserved parameters begin with `$`. They are consumed by the framework and must not be used as arbitrary keys.

| Name | Type | Description |
|------|------|-------------|
| `$installer` | Text | Installer file name or path; used by `Install` and `Uninstall` actions |
| `$service` | Text | System service name; used by all service-management actions |
| `$timeout` | Text | Duration string for the phase timeout (e.g., `"30s"`, `"2m"`, `"1h"`) |
| `$network_interface` | Text | NIC name for `DisruptNetworkStart`; omit to use the default interface |
| `$network_mode` | Text | Network disruption mode: `disable` (disable NIC) or `firewall` (block via rules) |

Duration format for `$timeout`:
- Seconds: `"30s"`
- Minutes: `"5m"`
- Hours: `"1h"`
- Combined: `"1m30s"`

---

## Variable Types

Variables follow the same type system as parameters (`Text`, `Bool`, `U64`, `I64`, `F64`, `Obj`, `Vec`, `Null`) and the same OS-split structure.

```yaml
variables:
  base_url: "https://myapp.internal"   # global Text variable
  retry_count: 3                        # global U64 variable

  windows:
    app_folder: C:\Program Files\myapp
    temp_path: C:\ProgramData\myapp\tmp

  linux:
    app_folder: /opt/myapp
    temp_path: /tmp/myapp
```

---

## Built-in Variables

These variables are injected automatically by the framework and are always available. They cannot be overridden.

| Variable | Value |
|----------|-------|
| `${os}` | `Windows` or `Linux` — the agent's operating system |
| `${arch}` | `X86`, `X64`, `ARM64`, or `ARM` — the agent's CPU architecture |
| `${hostname}` | The agent machine's hostname |

---

## Variable Interpolation

Interpolate variables into string parameter values using `${variable_name}`. The braces are required.

```yaml
parameters:
  windows:
    install_parameters:
      DATA_DIR: "${app_folder}\\data"    # resolves to C:\Program Files\myapp\data
      LOG_PATH: "${app_folder}\\logs\\${hostname}.log"
```

Interpolation rules:
- Applies only to `Text`-typed parameter values (strings).
- Unknown variable names are left as-is — they are not errors.
- Interpolation is performed after merging global and OS-section variables.
- Nested `Obj` values are resolved recursively; `Vec` elements are each resolved.

---

## Lab File Variables

When a lab defines `files:`, each key becomes a variable accessible as `${lab:key}`.

```yaml
# Laboratory definition
laboratories:
  - id: staging
    files:
      installer: Setup-staging.msi
      config: config-stg.json

# Usage in parameters (any scope)
parameters:
  windows:
    $installer: "${lab:installer}"    # resolves to Setup-staging.msi
    install_parameters:
      CONFIG_PATH: "${app_folder}\\${lab:config}"
```

The `${lab:key}` form is only available within a lab run; it resolves to an empty string if no lab is active.

---

## Override Merging Rules

When a lab specifies `overrides:`, the merge follows these rules:

1. Lab `overrides:` completely replaces the global `parameters:` block (not a deep merge).
2. Within the resolved parameter block, OS-section keys override global keys.
3. Lab `variables:` are deep-merged with global `variables:` — lab values win on conflict.
4. Lab `files:` are injected as additional variables under the `lab:` namespace.

Example — what the agent sees after merging:

```yaml
# Global parameters
parameters:
  app_version: "1.0.0"
  windows:
    $service: myapp
    install_parameters:
      SERVER: prod.internal

# Lab overrides
overrides:
  app_version: "1.0.0-staging"
  windows:
    $service: myapp
    install_parameters:
      SERVER: staging.internal   # replaces prod value

# Effective parameters seen by the staging lab agent:
# app_version: "1.0.0-staging"
# $service: myapp               (from windows section)
# install_parameters.SERVER: staging.internal
```

---

## Common Patterns

### Environment-specific endpoints

```yaml
laboratories:
  - id: staging
    overrides:
      windows:
        install_parameters:
          SERVER: staging.example.com:443
          ENV: staging
  - id: production
    overrides:
      windows:
        install_parameters:
          SERVER: prod.example.com:443
          ENV: production
```

### Timeout tuning per lab

```yaml
overrides:
  windows:
    $timeout: "120s"    # staging agents may be slower
```

### Cross-platform lab

```yaml
overrides:
  windows:
    $installer: Setup.msi
    $service: myapp
    install_parameters:
      DATA_DIR: C:\ProgramData\myapp
  linux:
    $installer: myapp.deb
    $service: myapp
    install_parameters:
      DATA_DIR: /var/lib/myapp
agents:
  - role: WinNode
    os: Windows
    required: true
  - role: LinuxNode
    os: Linux
    required: true
```
