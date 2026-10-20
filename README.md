# Moxidize

A simple tool for testing application packages across multiple platforms.

```
┌─────────────────────────────────────────────────────────────┐┌────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐
│Agent logs           Shows an agent logs                     ││______________                     ________                  ______                                                                             │
│Stop agent logs      Stops receiving agent logs              ││__  ____/__  /_______ ________________  __ )____________________  /_                                                                            │
│App logs             Shows app logs of an agent              ││_  /    __  __ \  __ `/  __ \_  ___/_  __  |  _ \_  __ \  ___/_  __ \                                                                           │
│Stop app logs        Stops receiving app logs                ││/ /___  _  / / / /_/ // /_/ /(__  )_  /_/ //  __/  / / / /__ _  / / /                                                                           │
│Create scenario      Creates a new testing scenario          ││\____/  /_/ /_/\__,_/ \____//____/ /_____/ \___//_/ /_/\___/ /_/ /_/                                                                            │
│Start scenario       Starts a testing scenario               │└────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
│Stop scenario        Stops a testing scenario                │┌Agent Logs──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐
│Edit scenario        Edit parameters of scenario             ││ 2024-03-24 08:02:12 | main | INFO  | Sent completed task                                                                                       │
│List scenarios       List all file scenario                  ││ 2024-03-24 08:02:12 | main | INFO  | Task to execute ID=37 Start=0 Limit=10000 TTL=-1711263722018                                              │
│List test scenarios  List all testing scenarios              ││ 2024-03-24 08:02:11 | main | INFO  | NextTask(AgentTask { id: 37, scene_id: 3, agent: "bccbdf7d-093e-911b-a2c0-047c16c20e40", limit: 10000, pre│
│Backup               Saves the server state                  ││ 2024-03-24 08:02:11 | main | INFO  | Sent completed task                                                                                       │
│Report               Generates a markdown report             ││ 2024-03-24 08:02:11 | main | INFO  | Task to execute ID=36 Start=0 Limit=10000 TTL=-1711263721195                                              │
│Exit                 Exists the interface                    ││ 2024-03-24 08:02:10 | main | INFO  | NextTask(AgentTask { id: 36, scene_id: 3, agent: "bccbdf7d-093e-911b-a2c0-047c16c20e40", limit: 10000, pre│
│                                                             ││ 2024-03-24 08:02:10 | main | INFO  | Sent completed task                                                                                       │
│                                                             ││ 2024-03-24 08:02:10 | main | INFO  | Task to execute ID=35 Start=0 Limit=10000 TTL=-1711263720340                                              │
│                                                             ││ 2024-03-24 08:02:10 | main | INFO  | NextTask(AgentTask { id: 35, scene_id: 3, agent: "bccbdf7d-093e-911b-a2c0-047c16c20e40", limit: 10000, pre│
│                                                             ││ 2024-03-24 08:02:09 | main | INFO  | Sent completed task                                                                                       │
│                                                             ││ 2024-03-24 08:02:09 | main | INFO  | Task to execute ID=34 Start=0 Limit=30000 TTL=-1711263699522                                              │
│                                                             ││ 2024-03-24 08:02:09 | main | INFO  | NextTask(AgentTask { id: 34, scene_id: 3, agent: "bccbdf7d-093e-911b-a2c0-047c16c20e40", limit: 30000, pre│
│                                                             ││ 2024-03-24 08:02:08 | main | INFO  | Sent completed task                                                                                       │
│                                                             ││ 2024-03-24 08:02:08 | main | INFO  | Task to execute ID=33 Start=0 Limit=30000 TTL=-1711263698697                                              │
│                                                             ││ 2024-03-24 08:02:08 | main | INFO  | NextTask(AgentTask { id: 33, scene_id: 3, agent: "bccbdf7d-093e-911b-a2c0-047c16c20e40", limit: 30000, pre│
│                                                             ││ 2024-03-24 08:02:07 | main | INFO  | Sent completed task                                                                                       │
│                                                             ││ 2024-03-24 08:02:07 | main | INFO  | Task to execute ID=32 Start=0 Limit=30000 TTL=-1711263697882                                              │
│                                                             ││ 2024-03-24 08:02:07 | main | INFO  | NextTask(AgentTask { id: 32, scene_id: 3, agent: "bccbdf7d-093e-911b-a2c0-047c16c20e40", limit: 30000, pre│
│                                                             ││ 2024-03-24 08:02:07 | main | INFO  | Sent completed task                                                                                       │
│                                                             ││ 2024-03-24 08:02:07 | main | INFO  | Task to execute ID=31 Start=0 Limit=30000 TTL=-1711263697067                                              │
└─────────────────────────────────────────────────────────────┘│ 2024-03-24 08:02:06 | main | INFO  | NextTask(AgentTask { id: 31, scene_id: 3, agent: "bccbdf7d-093e-911b-a2c0-047c16c20e40", limit: 30000, pre│
┌─────────────────────────────────────────────────────────────┐│ 2024-03-24 08:02:06 | main | INFO  | Sent completed task                                                                                       │
│Start scenario OK                                            ││ 2024-03-24 08:02:06 | main | INFO  | Task to execute ID=30 Start=0 Limit=30000 TTL=-1711263696248                                              │
│Pruebas Full                                                 │└38/38───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
│Scenario ID?                                                 │┌App Logs────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐
│Stop scenario OK                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│Scenario ID?                                                 ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
│                                                             ││                                                                                                                                                │
└─────────────────────────────────────────────────────────────┘└────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```


# Index
1. [Scenario design](#scenario-design)
2. [Report generation](#report-gen)
3. [Intercept HTTP requests](#http-intercept)
4. [Building](#building)

## Scenario design<a id="scenario-design"></a>

```yaml
name: All tests
description: All tests
parameters:
  app_version: "1.2.0"
  targets: 
    - "arch:x86"
    - "arch:x64"
    - "name!:.*Debug.*"
  user_name: CNCMS\TestUser # User to start interactive session
  user_password: TestUser123$ # Password to start interactive session
  # Name of the application service. Used by StartAppService and StartService
  service_name: superprogram 

  install_parameters:
    SERVER: 10.0.0.2:443
    API_KEY: 12345
  # Test that installation parameters give an error
  install_error_parameters:
    SERVER: not_a_hostname:123:123
    API_KEY: null
  # (Optional) extra command line after /i xxx.msi /qn ...
  install_command: /lv install_log.txt SERVER=10.0.0.2 API_KEY=12345 
  # Custom command for desinstallation
  uninstall_command: ... 
  # Custom parameters for desinstallation
  uninstall_parameters:
    force: true
  # All files and folders used by our application that needs to be cleaned after
  application_folders:
    - C:\Program Files\program
    - C:\ProgramData\program
    - "%APPDATA%\\Temp\\program"
  # https://serverfault.com/questions/813506/setting-environment-variable-for-service
  service_env_vars: # Custom env vars for the application service
    TEMP: C:\ProgramData\moxidize\app_temp
    TMP: C:\ProgramData\moxidize\app_temp
  user_env_vars: # Custom env vars for the user session
    TEMP: C:\ProgramData\moxidize\user_temp
    TMP: C:\ProgramData\moxidize\user_temp

variables:
  application_folder: C:\Program Files\program
files:
  - "Superprogram file.exe"
actions:
  - name: UninstallWithUninstaller
    action: Execute
    parameters:
      command: "$application_folder\\uninstaller.exe --force"

scenario:
  cleanup:
    phase:
      - RestartMachine

scene_preparation:
  phase_timeout: 10s
  cleanup:                 # best effort: a failing cleanup action is reported as a warning
    actions:               # (status "ignored") and never fails the scene or the run
      - Uninstall
      - CleanFolders
      - ResetEnvVars
      - CloseUserSession
  before: # Before executing a scenario
    actions:
      - CleanFolders # Clean all application folders/files
      - SetupEnvVars
  after_first: # After executing the first phase
    actions: []
  before_last: # Before executing the last phase
    actions:
      - ExtractApplicationData
  after: # After executing a scenario
    actions:
      - CleanTmpFolder
      - ResetEnvVars
      - CloseUserSession

scenes:
  - name: Simple Install/Uninstall
    description: The app must be installed and uninstalled
    phases:
      - Install
      - StartUserSession
      - Uninstall

  - name: Install y Uninstall desde uninstaller.exe
    description: The app must be installed and uninstalled using uninstall.exe
    phases:
      - Install
      - UninstallWithUninstaller
  - name: Instalar y actualizar a través del servidor
    description: The app must be updating by the Server (custom command)
    phases:
      - Install
      - UpdateByWeb # Custom command
      - RestartService
  - name: Instalar e instalar encima
    description: The app must be installed and cannot be installed if it's alredy installed
    phases:
      - Install
      - InstallAlredyInstalledError # Install when its alredy installed. Must give error
      - InstallParameterError # Install with erroneous parameters. Must give error
```

## Multi-file scenarios<a id="multi-file"></a>

Scenarios that share most of their setup can keep it in one place. Put a `main.yaml` in a directory under `SCENARIOS`; every other `.yaml`/`.yml` file in that directory is a scenario of its own that **inherits** from it, so it only writes its `name`, its `scenes` and whatever it changes. A directory without a `main.yaml` works as before: each file is a complete scenario.

```
scenarios/
  minimal.yaml            standalone, as before
  multi_file/
    main.yaml             the shared base (not a scenario itself)
    install_smoke.yaml    name + scenes only
    service_restart.yaml  overrides a parameter and the preparation timeout
  other_product/          a separate group: it does not inherit from multi_file/
    main.yaml
    ...
```

Subdirectories are separate groups (nothing is inherited from a parent directory). `main.yaml` is itself listed as a scenario only if it has a `name` and non-empty `scenes`, and those scenes are not inherited by its siblings.

| Field | How a file combines with `main.yaml` |
|---|---|
| `parameters`, `variables` | Merged key by key, nested maps included, per scope (global/`windows`/`linux`): a file can change `install_parameters.SERVER` and keep the other `install_parameters` keys. Lists and scalars replace; `key: ~` unsets |
| `files` | `main.yaml`'s entries, then the file's that are not already there |
| `actions` | By `name`: a file's action replaces the one in `main.yaml`; new ones are added |
| `machine_profiles` | By key: a file's profile replaces the one in `main.yaml` |
| `scene_preparation` | By bucket (`before`, `cleanup`, …): a file's bucket replaces `main.yaml`'s, it does not append. `phase_timeout` overrides |
| `laboratories` | By `id`: a file's lab replaces the one in `main.yaml` wholesale |
| `name`, `description`, `scenes`, `triggers`, `builds` | Never inherited: each file defines its own (a shared trigger would fire every scenario on one version event) |

A file in a group may omit `variables`, `parameters`, `actions` and `scene_preparation`, and may not use unknown top-level keys: a typo such as `paramters:` is an error there (standalone files keep ignoring unknown keys, as before).

Loading is deterministic: directories are read in name order, `main.yaml` first in its directory, hidden files and non-YAML files are ignored, symbolic links to directories are not followed. Scenario names must be unique across the whole tree: the first file wins and a later one with the same name is reported and skipped.

When a file cannot be loaded it is skipped and the others still load; a `main.yaml` that is not valid skips its whole group, and two base files (`main.yaml` and `main.yml`) in one directory are ambiguous and skip it too. Startup logs each skipped file. `moxidize-cli reload` (and the TUI `reload_scenarios` command, and `POST /_user/reload`) reports them: `loaded` and a list of `{file, message}`. If a reload loads nothing because of errors, the scenarios already loaded are kept, so a typo cannot empty the list. A scenario cloned into a testing scenario shows as `Diverged` after its `main.yaml` changes; `resync` picks the change up.

## Report Generation<a id="report-gen"></a>

<details>
<summary>Show Report</summary>

># Pruebas Full
>
>## Simple Install/Uninstall
>
><details>
><summary>Show test</summary>
>
>|ID|State|Action|Agent|Hostname|Error|
>|-----|-----|-----|-----|-----|-----|
>|0|❌|CleanFolders|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1|Custom action CleanFolders not found|
>|1|❌|SetupEnvVars|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1|Custom action SetupEnvVars not found|
>|2|❌|Install|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1|Installer name "$installer" not found|
>|3|✅|StartUserSession|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1||
>|4|❌|ExtractApplicationData|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1|Custom action ExtractApplicationData not found|
>|5|❌|Uninstall|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1|Installer name "$installer" not found|
>|6|✅|CleanTmpFolder|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1||
>|7|❌|ResetEnvVars|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1|Custom action ResetEnvVars not found|
>|8|✅|CloseUserSession|db4fd010-52e4-4c30-a52a-d3e4a90b216a|PC-TEST-1||
></details>
>
></details>

## Http interception<a id="http-intercept"></a>

The Moxidize server can sit between the application under test and its server: a reverse proxy that forwards every request, **records each exchange**, and checks them against expectations declared in the scenario.
The application must trust the proxy's certificate (its CA must be the one the application accepts) and its configured server name must resolve to the Moxidize server and match the certificate's name.

### Pointing the proxy at the real server

Environment variables, read at start (all optional; each problem is reported together at startup):

| Variable | Meaning |
|---|---|
| `MOXIDIZE_PROXY_LISTEN` | `host:port` of a second listener serving only the proxy. With `MOXIDIZE_PROXY_TLS_CERT` / `MOXIDIZE_PROXY_TLS_KEY` it presents its own certificate (the one the application trusts) while the agent API keeps its own. Without it the proxy is the fallback route on the main port |
| `MOXIDIZE_TLS_CERT` / `MOXIDIZE_TLS_KEY` | Certificate chain and key for the main listener, instead of the compile-time pair |
| `MOXIDIZE_PROXY_UPSTREAM` | Target when the run names none, e.g. `http://10.0.0.5:29080` |
| `MOXIDIZE_PROXY_ALLOWED_TARGETS` | `host:port` list exempt from the SSRF guard. Loopback, RFC 1918 and link-local targets are refused otherwise, which includes most lab dispatchers |
| `MOXIDIZE_PROXY_UPSTREAM_CA` | Extra root certificate for an https target with a private CA |
| `MOXIDIZE_PROXY_UPSTREAM_TIMEOUT_SECS` | Default 300, `0` for none. Must exceed the longest long-poll the application uses |
| `MOXIDIZE_PROXY_MAX_BODY_BYTES` | Default 10 MiB |
| `MOXIDIZE_PROXY_PRESERVE_HOST` | Default `true`: the client's `Host` header is forwarded |
| `MOXIDIZE_PROXY_ALLOW_UNKNOWN_CLIENTS` | Forward clients no moxidize-agent registered from (recorded, never attributed to a run). Default `false` (401) |
| `MOXIDIZE_PROXY_CLIENT_ID_HEADER` | Request header whose value is recorded as `client_id` in captures (e.g. the id the application announces for itself). Unset by default |
| `MOXIDIZE_PROXY_TRUST_XFF` | Believe `X-Forwarded-For` when attributing a request to an agent. Default `false` |

The target of a request is, in order: the run's own `remote_server` (scenario parameter, or `moxidize-cli run --remote-server`), the configured upstream, the global scenario value. A target written as `host:port` is reached over https; write `http://host:port` for plain http.
A client is attributed to an agent by source IP, so there must be one moxidize-agent per machine.
Headers are forwarded exactly once, hop-by-hop headers are dropped, redirects are returned to the client, and bodies (including compressed ones) pass through untouched. Replies carry `Via: 1.1 moxidize`; a failed upstream is a 502 (504 on timeout) with a JSON error.

### Recording

With `MOXIDIZE_PROXY_CAPTURE_FILE=<path>` every exchange is appended as one JSON line (`moxidize.capture/v1`), flushed per line, and a `<path>.summary.json` is written at shutdown. Independently of that file, the traffic of an agent that is part of a run is filed under that run (see *Run evidence*). A line has the method, path and query, both sides' headers and body (JSON parsed, gzip/deflate decoded; the wire size and a SHA-256 are kept too), the upstream URL, the client identity (see `MOXIDIZE_PROXY_CLIENT_ID_HEADER`), timing, any proxy error, and the expectations the exchange resolved.

Secrets are not stored. Header values (`x-api-key`, `authorization`, `cookie`, `set-cookie`) and JSON values under `token`, `api_key`, `apikey`, `password`, `secret`, `jwt`, `private_key` are replaced by `<redacted sha256:<12 hex> len:<n>>`. A secret found that way is then scrubbed from everything else too, wherever the same value turns up (another key, the URL, a text body, a later exchange of the run), and carries the same fingerprint, so exchanges can still be correlated. Override the lists with `MOXIDIZE_PROXY_REDACT_HEADERS` / `MOXIDIZE_PROXY_REDACT_JSON_KEYS` (`none` turns one off). A JSON body larger than `MOXIDIZE_PROXY_CAPTURE_MAX_BODY` (default 1 MiB) is not stored at all, only its sizes and hash, because a cut-off document cannot be redacted. Redaction is by value and key name: a secret that appears only in a free-text body cannot be recognised.

### Expectations: `HttpRequest` and `HttpResponse`

These actions are never sent to an agent. The server evaluates them against the exchanges of the agent under test, and a scene's phase does not advance until they resolve. Declare them as custom actions:

```yaml
actions:
  - name: ExpectHeartbeats
    action: HttpResponse
    parameters:
      match_method: POST
      match_path: /api/config      # * and ? wildcards
      script: 'status_code == 200'      # Rhai, must return true
      min_count: 3
      timeout: 120s
```

| Parameter | Default | Meaning |
|---|---|---|
| `script` | required | Rhai. Scope: `headers` (a map of lowercase names), `body` (when JSON), `path`, `method`, `query`; `HttpResponse` also has `status_code` and sees the response's headers and body, `HttpRequest` the request's |
| `match_method`, `match_path` | any | Which exchanges are considered |
| `min_count` | 1 (`any`), 0 (`all`) | How many must pass |
| `mode` | `any` | `any` passes as soon as `min_count` exchanges pass and fails at the deadline. `all` fails on the first matching exchange the script rejects and otherwise passes when the window closes: it watches a period |
| `timeout` | the phase timeout | Counted from when the phase becomes active. Exchanges since the run started are considered, so traffic that happened during an earlier phase counts |

A result carries the capture sequence numbers it rests on (`#seq`), which index the run's `traffic/<agent>.jsonl`. An exchange the proxy itself failed (upstream down) never satisfies an `HttpResponse` expectation. A misconfigured expectation fails at once with a message instead of waiting for its timeout.
`scenarios/traffic_expectations.yaml` is a complete example: it installs an application on pool machines, points it at the proxy, and asserts registration, heartbeats, log uploads and the absence of server errors. Adapt its endpoints, scripts and config file to your product.

### Profiles: values chosen per run, not written in the scenario

A scenario is a template. What changes between runs (the product version under test, the environment it reports to) lives in **profiles**, small YAML files in the server's profiles directory (`MOXIDIZE_PROFILES_DIR`, default `<data dir>/profiles`, `/etc/moxidize/profiles` when packaged). A new release is a new file there; no scenario changes.

```yaml
# profiles/release-1.3.0.yaml
description: Release 1.3.0
extends: [release-1.2.0]      # optional: profiles applied first
variables:                    # same shape as a scenario's variables (also windows:/linux: buckets)
  version: "1.3.0"            # quote versions: an unquoted 1.30 would lose its zero (such a file is refused)
parameters: {}                # same shape as a scenario's parameters
```

The scenario refers to the values with `${version}` and says what it needs:

```yaml
required_variables: [version]     # a run without a value is refused at start, naming what is missing
default_profiles: [staging]       # applied first on every run
parameters:
  windows:
    $installer: "myapp-${version}-x86_64.msi"
files:
  - "myapp-${version}-x86_64.msi"  # expanded before the file check: a missing installer is reported up front
```

```
moxidize-cli run --id "Versioned Install" --profile release-1.3.0             # one profile
moxidize-cli run --id "Versioned Install" --profile release-1.3.0 --profile eu   # several: later ones win
moxidize-cli run --id "Versioned Install" --profile release-1.3.0 --var version=1.3.1   # explicit values win over all
moxidize-cli list-profiles                  # what the server offers, with values (credentials masked)
moxidize-cli reload                         # re-reads scenarios and profiles; reports files it skipped
```

Precedence, lowest to highest: the scenario, its laboratory, the profiles in order (the scenario's `default_profiles` first), then `--param`/`--var`. A profile value really wins: it also replaces the same name in the scenario's `windows`/`linux` bucket and the laboratory's. Values from a version trigger (`trigger_version`...) come last; a trigger can name profiles too (`triggers: - software: myapp, profiles: [staging]`). `start-scenario --profile` works the same; `start-scenario-all-labs` takes no profile, use `run --lab a --lab b --profile ...`.

What a run used is recorded: `history` shows the profiles and values (`staging+release-1.3.0 (version=1.3.0)`), and so do `summary.json`, `report.html` and `index.html`. Values of credential-like names (`api_key`, `password`, `token`, names containing `pass` or `cert`) are masked there. Put credentials in a profile rather than in a scenario, and keep the profiles directory readable only by the service account. `profiles/` in this repository has samples, and `scenarios/versioned_install.yaml` is a template that uses them.

### Where the server keeps things

Everything the server writes hangs off one data directory, `MOXIDIZE_DATA_DIR` (default: the current directory; the packaged service sets `/var/lib/moxidize`). Logs and scenarios have their own settings because they usually live elsewhere.

```
/etc/moxidize/moxidize.env            configuration (see moxidize.env.example), root:moxidize 640
/etc/moxidize/scenarios/              SCENARIOS: scenario YAML files
/etc/moxidize/profiles/               MOXIDIZE_PROFILES_DIR: profiles (see Profiles)
/var/lib/moxidize/database/           live state (agents, runs, scenarios), JSON, owner-only
/var/lib/moxidize/tokens.json         issued tokens, owner-only
/var/lib/moxidize/workspace/files/    installers agents download: put them here yourself
/var/lib/moxidize/workspace/uploads/<run_id>/   what agents upload during a run
/var/lib/moxidize/archive/            evidence bundles of finished runs (see Run evidence)
/var/lib/moxidize/backups/            output of `backup-db`
/var/log/moxidize/                    MOXIDIZE_LOG_DIR: one log per agent
```

`database/` is the state of runs in progress; `archive/` is the permanent record of finished ones. The service unit asks systemd to create these directories with the right owner (`StateDirectory`, `LogsDirectory`, `ConfigurationDirectory`) and the package creates the `moxidize` account, so a fresh install needs no manual setup beyond `moxidize.env`. An agent cannot overwrite a file in `workspace/files/`; its uploads go to its run's folder and are copied into that run's evidence bundle (`uploads/`, files over 25 MiB are only listed). File names with a path separator or `..` are rejected for both upload and download.

### Files a scenario needs

Files named in `files:` and used by a parameter (`$installer: MyApp.msi`) must be in the server's file store (`<data dir>/workspace/files/`; the flat `workspace/` used before is still searched). A run is refused at start, with the missing file names in the error, when a file needed by the operating system of a connected agent is absent: a Windows-only pool is not asked for the `.deb`.

### Run evidence

When a run finishes, the server writes a bundle under `MOXIDIZE_RUNS_DIR` (default `<data dir>/archive`; a pre-existing `<data dir>/runs` with an index is still used when there is no `archive`) and keeps it after the in-memory run is pruned; bundles older than `MOXIDIZE_RUN_RETENTION_DAYS` (default 90, `0` keeps them) are removed at startup and every 6 hours.

```
archive/index.jsonl                one line per archived run (scenario, lab, trigger, duration, pass/fail counts, status per scene)
archive/index.html                 overview of all runs, linking each report.html
archive/<run_id>/run.json          the run, secrets redacted
archive/<run_id>/report.md|json|html    results, expectations with their evidence, traffic table
archive/<run_id>/junit.xml         one test case per task result and expectation
archive/<run_id>/summary.json      the run's index line
archive/<run_id>/logs/<file>.log   the run's share of each agent log (idle "waiting" lines dropped, last 4 MiB per file)
archive/<run_id>/traffic/<agent>.jsonl   every proxied exchange, written live
archive/<run_id>/traffic/stats.json      per endpoint: count, statuses, p50/p95/max latency
archive/<run_id>/SHA256SUMS
```

```
moxidize-cli archive                       # list bundles
moxidize-cli export --run <id> -o out.tgz  # download one
moxidize-cli history --scenario smoke --status fail --limit 10
moxidize-cli compare <run-a> <run-b>       # scenes whose status differs
moxidize-cli flaky --last 20               # scenes that both passed and failed
```

A run stopped by hand is archived with status `aborted`. A run started by a version trigger records the detected `software version` as its trigger, and the scenario receives it as the `trigger_software`, `trigger_version` and `trigger_environment` parameters. `index.html` and `report.html` are plain files: serve the runs directory with any static server.

## Building<a id="building"></a>
The project uses a custom cargo command: [Xtask](https://github.com/matklad/cargo-xtask) to build all the components.

### Preparation
The server address is statically setted in the agent as to not have a configuration file. Create the file `.cargo/config.toml` with the following content:

```toml
[env]
CA_CERT = "..\\..\\.cargo\\myCA.pem"
SERVER_CERTIFICATE = "..\\..\\.cargo\\certs.crt"
SERVER_KEY = "..\\..\\.cargo\\key.key"
SERVER_PORT = "443"
SERVER_ADDRESS = "security.com"

[alias]
xtask = "run --package xtask --"
```

The certificate and keys can be generated with:

```
openssl genrsa -out myCA.key 2048
openssl req -x509 -new -nodes -key myCA.key -sha256 -days 10000 -out myCA.pem -subj "/C=ES/ST=Madrid/L=Madrid/O=SecSamDev/OU=Central/CN=secsamdev.com/emailAddress=samuel.garces@protonmail.com"
openssl genrsa -out key.key 2048
openssl req -new -key key.key -out test_server.csr -subj "/C=ES/ST=Madrid/L=Madrid/O=SecSamDev/OU=Security/CN=security.secsamdev.com/emailAddress=samuel.garces@protonmail.com"
openssl x509 -req -in test_server.csr -CA myCA.pem -CAkey myCA.key -CAcreateserial -out certs.crt -days 10000 -sha256 -extfile test_server.ext
```

### Build Agent
This only builds the agent, not the installer. To use as a standalon executable for testing:

`cargo xtask build-agent --target-dir "~\BuildDir\Moxidize\Agent" --no-service`

For production (windows service):
`cargo xtask build-agent --target-dir "~\BuildDir\Moxidize\Agent"`

On Windows the x64/x86 agent is built for Windows 7 compatibility: xtask installs a pinned nightly toolchain with `rust-src` and builds the `x86_64-win7-windows-msvc` / `i686-win7-windows-msvc` targets with `-Z build-std` (stable's std needs Windows 8+). ARM64, server and CLI use stable. When bumping `windows*`, `ring`, `getrandom` or the nightly date, check the agent's import table (`dumpbin /imports`) for Windows 8+ imports such as `api-ms-win-core-synch-l1-2-0.dll`, `ProcessPrng` or `GetSystemTimePreciseAsFileTime`.

### Build Agent installer

For the installer its needed [WixV3](https://wixtoolset.org/docs/wix3/) and [cargo-wix](https://github.com/volks73/cargo-wix)

`cargo xtask build-installer --target-dir "~\BuildDir\Moxidize\Agent"`

### Build Linux packages (deb + rpm)

On Linux, `build-installer` produces both `.deb` and `.rpm` packages for the agent, server, and CLI. It requires [cargo-deb](https://github.com/kornelski/cargo-deb) and [cargo-generate-rpm](https://github.com/cat-in-136/cargo-generate-rpm) on the build host:

```
cargo install cargo-deb
cargo install cargo-generate-rpm
```

Then run:

`cargo xtask build-installer --target-os linux --target-dir "~/BuildDir/Moxidize"`

This builds each crate and packages it with both formats, using the `[package.metadata.deb]` / `[package.metadata.generate-rpm]` sections in each crate's `Cargo.toml`. The agent and server packages also install and enable a systemd service (unit files under `agent/debian/` + `agent/rpm/`, and `server/debian/` + `server/rpm/`).

### Build server

`cargo xtask build-server --target-dir "~\BuildDir\Moxidize\Server"`

### Build user cli

`cargo xtask build-user --target-dir "~\BuildDir\Moxidize\User"`

## User App Usage

The `moxidize-cli` binary now supports two modes:

1. TUI mode (default): run without arguments.
2. Command mode: run a subcommand for one-shot automation/scripting.

### Launch TUI

`moxidize-cli`

### Run one-shot commands

`moxidize-cli list-agents`

`moxidize-cli list-scenarios`

`moxidize-cli list-test-scenarios`

`moxidize-cli start-scenario --id basic_scenario`

`moxidize-cli stop-scenario`

`moxidize-cli create-scenario --id smoke-run --base-id basic_scenario`

`moxidize-cli backup-db --name backup-2026-04-22`

`moxidize-cli report`

### Stream logs from command mode

Use `--timeout-secs` to limit stream duration and `--max-events` to cap lines read.

`moxidize-cli agent-logs --agent agent-01 --timeout-secs 30 --max-events 100`

`moxidize-cli agent-logs-all --timeout-secs 30`

`moxidize-cli app-logs --agent agent-01 --timeout-secs 30 --max-events 100`

`moxidize-cli app-logs-all --timeout-secs 30`

### JSON output

Pass `--json` to print command responses in JSON format.

`moxidize-cli --json list-agents`