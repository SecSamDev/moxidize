# Moxidize Action Catalog

Complete reference for all built-in `TestActionType` variants. Use these names in scene `phases:` lists and in custom action definitions.

Actions are referenced by their exact name (case-sensitive). Custom action names can be any string and are defined under the top-level `actions:` key of a scenario.

---

## Installation & Service Management

| Action | Description |
|--------|-------------|
| `Install` | Install the application using the configured `$installer` and `install_parameters` |
| `Uninstall` | Uninstall the application |
| `InstallWithError` | Attempt installation and assert a specific non-zero exit code |
| `StartService` | Start the system service named by `$service` |
| `StopService` | Stop the system service |
| `RestartService` | Stop then start the service |
| `ServiceIsRunning` | Assert the service is in a running state; fails the phase if not |
| `RestartHost` | Reboot the machine; subsequent phases resume after reconnect |

---

## Execution & Scripting

| Action | Description |
|--------|-------------|
| `Execute` | Run an arbitrary executable with arguments |
| `RunScript` | Execute an inline script body |
| `WaitForCondition` | Poll a command on an interval until it exits 0 or a timeout is reached |

### `Execute` parameters

```yaml
- action: Execute
  parameters:
    windows:
      command: "${app_folder}\\tool.exe"
      args: ["--flag", "value"]
      working_dir: "C:\\Temp"
      expected_exit_code: 0      # omit to accept any exit code
```

### `RunScript` parameters

```yaml
- action: RunScript
  parameters:
    windows:
      interpreter: powershell    # sh | bash | cmd | powershell
      script: |
        Get-Service myapp | Start-Service
    linux:
      interpreter: bash
      script: |
        systemctl start myapp
```

### `WaitForCondition` parameters

```yaml
- action: WaitForCondition
  parameters:
    command: "curl -sf http://localhost:8080/health"
    interval: "5s"
    $timeout: "60s"
```

---

## File & Artifact Management

| Action | Description |
|--------|-------------|
| `Download` | Download a file from a URL to a local path |
| `UploadArtifact` | Upload a local file to the moxidize server for storage |
| `WatchLog` | Begin tailing a text file; new lines are captured as test output |
| `WatchLogStop` | Stop a previously started log watch |
| `AssertFile` | Assert a file exists, does not exist, or contains specific content |

### `Download` parameters

```yaml
- action: Download
  parameters:
    url: "https://example.com/file.zip"
    destination: "${app_folder}\\file.zip"
    sha256: "abc123..."            # optional integrity check
```

### `AssertFile` parameters

```yaml
- action: AssertFile
  parameters:
    path: "${app_folder}\\config.ini"
    exists: true                  # true | false
    contains: "SERVER=prod"       # optional content assertion
```

---

## Environment & Registry

| Action | Description |
|--------|-------------|
| `SetAppEnvVars` | Set multiple environment variables for the managed application |
| `SetEnvVar` | Set a single environment variable |
| `DeleteEnvVar` | Remove an environment variable |
| `ResetAppEnvVars` | Reset application environment variables to their defaults |
| `SetRegistryKey` | Create, update, or delete a Windows registry value |

### `SetEnvVar` parameters

```yaml
- action: SetEnvVar
  parameters:
    windows:
      name: MY_VAR
      value: "some-value"
```

### `SetRegistryKey` parameters

```yaml
- action: SetRegistryKey
  parameters:
    windows:
      key: "HKLM\\SOFTWARE\\MyApp"
      name: ServerUrl
      value: "https://prod.internal"
      delete: false              # true to remove the value
```

---

## Cleanup

| Action | Description |
|--------|-------------|
| `CleanTmpFolder` | Delete contents of the moxidize temp folder |
| `CleanAppFolder` | Wipe all application folders listed in `application_folders` parameter |

---

## User Session

| Action | Description |
|--------|-------------|
| `StartUserSession` | Open a user desktop session on the agent machine |
| `CloseUserSession` | Close the active user session |

---

## Metrics & Monitoring

| Action | Description |
|--------|-------------|
| `StartMetricsForProcess` | Begin collecting CPU and RAM data for a named process |
| `StopMetricsForProcess` | Stop process metrics collection and upload results |
| `StartMetricsForService` | Begin collecting metrics for the managed service |
| `StopMetricsForService` | Stop service metrics collection and upload results |

### `StartMetricsForProcess` parameters

```yaml
- action: StartMetricsForProcess
  parameters:
    process_name: myapp.exe
    interval: "2s"
```

---

## Network Disruption

| Action | Description |
|--------|-------------|
| `DisruptNetworkStart` | Disable the NIC or block traffic via firewall rules |
| `DisruptNetworkStop` | Restore network connectivity |

### `DisruptNetworkStart` parameters

```yaml
- action: DisruptNetworkStart
  parameters:
    $network_interface: "Ethernet 0"    # optional — default NIC if omitted
    $network_mode: firewall             # disable | firewall
```

---

## VM Provisioning

| Action | Description |
|--------|-------------|
| `SpawnVm` | Request a VM from the vm-spawner agent; the new VM becomes an additional agent |

---

## HTTP Interception

| Action | Description |
|--------|-------------|
| `HttpRequest` | Intercept an outbound HTTP request from the agent; apply a script to inspect or modify it |
| `HttpResponse` | Intercept an HTTP response; apply a script to inspect or modify it |

---

## Wait & No-op

| Action | Description |
|--------|-------------|
| `Wait` | Sleep for a fixed duration |
| `Null` | No operation; useful as a placeholder in custom action definitions |

### `Wait` parameters

```yaml
- action: Wait
  parameters:
    duration: "10s"
```

---

## Custom Actions

Define reusable aliases under the top-level `actions:` key. Custom actions wrap one or more built-in actions with preset parameters.

```yaml
actions:
  - name: CleanFolders
    description: Wipe temp and app folders before each scene
    phases:
      - CleanTmpFolder
      - CleanAppFolder

  - name: UninstallWithUninstaller
    description: Run the bundled uninstaller executable
    phases:
      - action: Execute
        parameters:
          windows:
            command: "${app_folder}\\uninstaller.exe"
            args: ["--force", "--silent"]
          linux:
            command: "${app_folder}/uninstall.sh"
            args: ["--force"]
```

Reference custom actions by name exactly like built-in actions:

```yaml
scenes:
  - name: Clean install
    phases:
      - CleanFolders          # custom action
      - Install               # built-in
      - ServiceIsRunning      # built-in
```
