# Moxidize

Moxidize tests an application the way a customer meets it: installed on real machines and VMs, upgraded, restarted, cut off from the network, talking to a server. A central **server** schedules work described in YAML **scenarios**; **agents** on the machines under test execute it; the proxy built into the server records (and, if you want, fakes) the traffic between the application and its backend. Every run leaves an evidence bundle: results, logs, traffic and a report.

```
                       ┌──────────────────────────────┐
  moxidize-cli ───────▶│        moxidize-server       │◀──────── scenarios/, profiles/
  (TUI or commands)    │  runs · tasks · evidence     │          files for agents to download
                       │  HTTP proxy · mock · expect  │
                       └───────▲──────────────▲───────┘
                  tasks/results│              │application traffic
                       ┌───────┴──────┐ ┌─────┴────────────────┐
                       │ moxidize-agent│ │ application under test│
                       │ (one/machine) │ │ (runs on that machine)│
                       └──────────────┘ └──────────────────────┘
```

## Index

1. [Components](#components)
2. [Quick start](#quick-start)
3. [Scenarios](#scenarios)
4. [Profiles](#profiles-values-chosen-per-run-not-written-in-the-scenario)
5. [Http interception, expectations and mocking](#http-interception-expectations-and-mocking)
6. [Running the server](#running-the-server)
7. [Running an agent](#running-an-agent)
8. [Building](#building)
9. [Command line](#command-line)
10. [Development](#development)

## Components

| Crate / binary | What it is |
|---|---|
| `common/` (`moxidize-core`) | Shared contracts: the scenario model, action names, task and result types, the agent and user APIs |
| `agent/` (`moxidize-agent`) | Runs on each machine under test. Keeps a connection to the server, polls for tasks, executes platform actions (Windows and Linux; the Windows agent is built for Windows 7 and later) and reports results and logs. A windows service or systemd unit in production |
| `server/` (`moxidize-server`) | The orchestration centre: loads scenarios and profiles, expands a run into tasks, matches tasks to connected agents, evaluates traffic expectations, serves the proxy, archives evidence |
| `user/` (`moxidize-cli`) | Terminal client: a TUI by default, one-shot commands for scripting and CI |
| `xtask/` | Build and packaging (`cargo xtask ...`): MSI for Windows, deb and rpm for Linux |

An agent has a **role**: a test machine (`RunExecutor`), a `Builder` that compiles software for a scenario, a `VmSpawner` that provisions VMs, or a `VersionDetector` that reports new software versions (which can start scenarios by themselves).

## Quick start

1. **Build** the three binaries (see [Building](#building)). The server's certificate and address are compiled into the agent and the CLI, so there is no configuration file on the machines under test.
2. **Run the server.** With the packages (`cargo xtask build-installer`) it is a systemd service configured in `/etc/moxidize/moxidize.env` (copy `server/moxidize.env.example`; set `ADMIN_USER` and `ADMIN_PASSWORD`). Put scenarios in `/etc/moxidize/scenarios/` and the installers agents download in `/var/lib/moxidize/workspace/files/`. See [Running the server](#running-the-server).
3. **Enrol the agents.** An agent registers with the enrolment token compiled into it (`MOXIDIZE_ENROLL_TOKEN`). Create one on the server with `moxidize-cli create-enrollment-token` (limit it with `--max-uses` and `--expires-in-secs`), or issue a token for one machine with `create-agent-token --agent-id <machine id>`. Install one agent per machine: the proxy tells machines apart by source address unless a scenario says otherwise.
4. **Log in and run something.**

```
moxidize-cli login --username admin
moxidize-cli list-agents
moxidize-cli list-scenarios
moxidize-cli run --id "Minimal Smoke Test"
moxidize-cli report
```

`scenarios/minimal.yaml` installs an application, checks its service and uninstalls it: copy it and replace the installers.

## Scenarios

A scenario is a YAML file. It says **what to do** (scenes made of phases), **with what** (parameters, variables, files) and **where** (the machines it needs). The server turns it into tasks, gives each task to a matching agent, and a phase does not start until the previous one is finished everywhere.

```yaml
name: Install, verify, uninstall
description: The application must install, run its service and uninstall cleanly

parameters:                      # read by the actions; windows:/linux: buckets per OS
  windows:
    $installer: MyApp.msi        # the installer the Install and Uninstall actions use
    $service: myapp              # the service the *Service actions use
    install_parameters:
      SERVER: ${server}
  linux:
    $installer: myapp.deb
    $service: myapp

variables:                       # ${name} in parameters and actions
  server: 10.0.0.1:443

files:                           # must exist in the server's file store, or the run is refused
  - MyApp.msi
  - myapp.deb

actions:                         # your own named actions, usable as phases
  - name: CleanFolders
    action: CleanAppFolder
    parameters:
      app_folder: /var/lib/myapp

# retain_installs: true   # keep installs after a scene ends, until the run ends (a scene's
#                         # `execution: {retain_installs: ...}` overrides it); default false

scene_preparation:               # hooks around every scene
  phase_timeout: 30s
  before:
    actions: [CleanTmpFolder]
  cleanup:                       # best effort: a failing cleanup is a warning, never a failure
    actions: [Uninstall, CleanTmpFolder]

scenes:
  - name: Install, verify, uninstall
    execution:
      os: Linux                  # machine requirements, see below
      requires_fresh_machine: false
    phases:
      - Install
      - ServiceIsRunning
      - Uninstall
```

**Actions** are the built-in verbs: install and uninstall packages, control services and the host, run commands and scripts, set environment variables and registry keys, download and upload files, watch logs, collect CPU and memory metrics, cut the network or kill a process, wait for a condition, check a file, start a user session, spawn a VM, and the server-side `HttpRequest`, `HttpResponse`, `HttpMock` and `HttpMockClear`. The reference with each action's parameters is `.claude/plugins/moxidize/skills/design-laboratory/references/actions.md`. An action name that is neither built in nor declared under `actions:` refuses the run at start.

**Where it runs.** A scene's `execution` picks machines by `os`, by `targets` (profiles declared under `machine_profiles` that match agents by OS, architecture, name or tags) and by strategy: every matching machine (`Broadcast`), one after another (`Iterate`), one (`Singleton`) or a percentage. `requires_fresh_machine` asks for a machine no earlier run has touched: a VM of the server's [snapshot VM pool](#fresh-machines-a-proxmox-ve-pool-of-snapshot-vms), rolled back for the scene, or else a VM from a `VmSpawner`. `vm_requirements` asks a `VmSpawner` for a VM first. A machine environment can also carry `variables` (text values): the machines it matches get them laid over the run's variables when their copy of a task runs, so one scene can install a different package on each flavor of machine (`environments: [{hostname: web-*, variables: {installer: app-el8.rpm}}, ...]`, the first matching environment wins). The preflight checks the files of every such variant.

**Laboratories, builds and triggers.**
- `laboratories:` run one scenario against several environments (staging, production, regions) by overriding parameters, variables and files and by declaring the agent slots each needs. `moxidize-cli run --lab <id>` picks one, `start-scenario-all-labs` runs them all. A slot may also list `hostname` patterns, so one lab can cover the machines of one flavor (a Linux distribution, say) when agents carry no tags.
- `builds:` have a `Builder` agent compile software before the scenario's `Download` and `Install` tasks are released.
- `triggers:` start the scenario when a `VersionDetector` reports a new version of a piece of software (with an allow-list, an environment matrix and a cooldown). The run receives the version as `trigger_software`, `trigger_version` and `trigger_environment`.

### Multi-file scenarios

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
| `files`, `required_variables`, `default_profiles` | `main.yaml`'s entries, then the file's that are not already there |
| `actions` | By `name`: a file's action replaces the one in `main.yaml`; new ones are added |
| `machine_profiles` | By key: a file's profile replaces the one in `main.yaml` |
| `scene_preparation` | By bucket (`before`, `cleanup`, …): a file's bucket replaces `main.yaml`'s, it does not append. `phase_timeout` overrides |
| `laboratories` | By `id`: a file's lab replaces the one in `main.yaml` wholesale |
| `retain_installs` | Scalar: the file's value wins, otherwise `main.yaml`'s |
| `phase_groups` | By name: a file's group replaces the one in `main.yaml` (see below) |
| `name`, `description`, `scenes`, `triggers`, `builds` | Never inherited: each file defines its own (a shared trigger would fire every scenario on one version event) |

A file in a group may omit `variables`, `parameters`, `actions` and `scene_preparation`, and may not use unknown top-level keys: a typo such as `paramters:` is an error there (standalone files keep ignoring unknown keys, as before).

### Phase groups: a sequence of phases written once

Scenes often start with the same phases (clean, install, configure, start, wait for registration). Define the sequence once under `phase_groups` (usually in `main.yaml`, so every file of the directory can use it) and reference it from a scene with `- group: Name`:

```yaml
phase_groups:
  Prepare: [Clean, Install, Start]
  Ready: [{ group: Prepare }, Verify]        # a group may use other groups
scenes:
  - name: smoke
    phases:
      - group: Ready
      - { action: Cleanup, ignore_failure: true }
```

Groups are expanded when the files are loaded, so the scene that runs has the plain list of phases (`moxidize-cli validate --phases <DIR>` prints that flat list for every scene, which is how to check that moving phases into a group changed nothing: save the output before, again after, and `diff`). A `group` entry takes no other keys: put `ignore_failure`, `timeout` or `critical` on the phases inside the group. An unknown group, groups that refer to each other and groups nested more than 8 deep are load errors of the file that uses them.

Loading is deterministic: directories are read in name order, `main.yaml` first in its directory, hidden files and non-YAML files are ignored, symbolic links to directories are not followed. Scenario names must be unique across the whole tree: the first file wins and a later one with the same name is reported and skipped.

When a file cannot be loaded it is skipped and the others still load; a `main.yaml` that is not valid skips its whole group, and two base files (`main.yaml` and `main.yml`) in one directory are ambiguous and skip it too. Startup logs each skipped file. `moxidize-cli reload` (and the TUI `reload_scenarios` command, and `POST /_user/reload`) reports them: `loaded` and a list of `{file, message}`. If a reload loads nothing because of errors, the scenarios already loaded are kept, so a typo cannot empty the list. A scenario cloned into a testing scenario shows as `Diverged` after its `main.yaml` changes; `resync` picks the change up.



## Profiles: values chosen per run, not written in the scenario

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

## Http interception, expectations and mocking

The Moxidize server can sit between the application under test and its server: a reverse proxy that forwards every request, **records each exchange**, checks them against expectations declared in the scenario and, when asked, answers requests itself from mock rules.
The application must trust the proxy's certificate (its CA must be the one the application accepts) and its configured server name must resolve to the Moxidize server and match the certificate's name.

### Pointing the proxy at the real server

Environment variables, read at start (all optional; each problem is reported together at startup):

| Variable | Meaning |
|---|---|
| `MOXIDIZE_PROXY_LISTEN` | `host:port` of a second listener serving only the proxy. With `MOXIDIZE_PROXY_TLS_CERT` / `MOXIDIZE_PROXY_TLS_KEY` it presents its own certificate (the one the application trusts) while the agent API keeps its own. Without it the proxy is the fallback route on the main port |
| `MOXIDIZE_TLS_CERT` / `MOXIDIZE_TLS_KEY` | Certificate chain and key for the main listener, instead of the compile-time pair |
| `MOXIDIZE_PROXY_UPSTREAM` | Target when the run names none, e.g. `http://10.0.0.5:29080` |
| `MOXIDIZE_PROXY_ALLOWED_TARGETS` | `host:port` list exempt from the SSRF guard (each entry must be exactly a host or `host:port`; anything else is a startup error). Targets a run names are refused when they hold credentials, a path or a query, or name a loopback, private, link-local, carrier-grade NAT, unique-local or `localhost` host in any spelling (IPv6, numeric, IPv4 inside IPv6), which includes most lab dispatchers. A DNS name that resolves to a private address is not caught |
| `MOXIDIZE_PROXY_UPSTREAM_CA` | Extra root certificate for an https target with a private CA |
| `MOXIDIZE_PROXY_UPSTREAM_TIMEOUT_SECS` | Default 300, `0` for none. Must exceed the longest long-poll the application uses |
| `MOXIDIZE_PROXY_MAX_BODY_BYTES` | Default 10 MiB. Limit for a request body and for an upstream response (a larger response is answered 502 `body_too_large`). Compressed bodies are decoded for capture and scripts up to 32 MiB; beyond that only sizes and the hash are kept |
| `MOXIDIZE_PROXY_PRESERVE_HOST` | Default `true`: the client's `Host` header is forwarded |
| `MOXIDIZE_PROXY_ALLOW_UNKNOWN_CLIENTS` | Forward clients no moxidize-agent registered from (recorded, never attributed to a run). Default `false` (401) |
| `MOXIDIZE_PROXY_CLIENT_ID_HEADER` | Request header whose value is recorded as `client_id` in captures (e.g. the id the application announces for itself). Unset by default |
| `MOXIDIZE_PROXY_TRUST_XFF` | Believe `X-Forwarded-For` when attributing a request to an agent. Default `false` |

The target of a request is, in order: the run's own `remote_server` (scenario parameter, or `moxidize-cli run --remote-server`), the configured upstream, the global scenario value. A target written as `host:port` is reached over https; write `http://host:port` for plain http.
A client is attributed to an agent by source IP, so there must be one moxidize-agent per machine.
Headers are forwarded exactly once, hop-by-hop headers are dropped, redirects are returned to the client, and bodies (including compressed ones) pass through untouched. Replies carry `Via: 1.1 moxidize`; a failed upstream is a 502 (504 on timeout) with a JSON error.

### Recording

With `MOXIDIZE_PROXY_CAPTURE_FILE=<path>` every exchange is appended as one JSON line (`moxidize.capture/v1`), flushed per line, and a `<path>.summary.json` is written at shutdown. Records wait in a queue of 4096 for the writer; if the disk cannot keep up the extra ones are dropped (counted as `dropped` in the summary) rather than slowing the proxied requests. Independently of that file, the traffic of an agent that is part of a run is filed under that run (see *Run evidence*). A line has the method, path and query, both sides' headers and body (JSON parsed, gzip/deflate decoded; the wire size and a SHA-256 are kept too), the upstream URL, the client identity (see `MOXIDIZE_PROXY_CLIENT_ID_HEADER`), timing, any proxy error, and the expectations the exchange resolved.

Secrets are not stored. Header values (`x-api-key`, `authorization`, `cookie`, `set-cookie`) and JSON values under `token`, `api_key`, `apikey`, `password`, `secret`, `jwt`, `private_key` are replaced by `<redacted sha256:<12 hex> len:<n>>`. Query-string and form-body values under the same key names are redacted too. A secret found that way is then scrubbed from everything else too, wherever the same value turns up (another key, the path, the URL, a text body, an error message, a later exchange of the run) and carries the same fingerprint, so exchanges can still be correlated. Secrets are remembered per run, up to 256 per run and 64 runs. Override the lists with `MOXIDIZE_PROXY_REDACT_HEADERS` / `MOXIDIZE_PROXY_REDACT_JSON_KEYS` (`none` turns one off). A JSON body larger than `MOXIDIZE_PROXY_CAPTURE_MAX_BODY` (default 1 MiB) is not stored at all, only its sizes and hash, because a cut-off document cannot be redacted. Redaction is by value and key name: a secret that appears only in a free-text body cannot be recognised.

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

Text parameters get `${var}` expanded with the run's variables (profiles and `--var` included; unknown names stay literal), and the script can read them as the map `vars` (`vars.version`).

A result carries the capture sequence numbers it rests on (`#seq`), which index the run's `traffic/<agent>.jsonl`. An exchange the proxy itself failed (upstream down) never satisfies an `HttpResponse` expectation. A misconfigured expectation fails at once with a message instead of waiting for its timeout.
`scenarios/traffic_expectations.yaml` is a complete example: it installs an application on pool machines, points it at the proxy, and asserts registration, heartbeats, log uploads and the absence of server errors. Adapt its endpoints, scripts and config file to your product.

### Mocking: moxidize answers instead of forwarding

The proxy can also act as the server. A run that sets the scenario parameter `mock_mode` answers requests from **mock rules** declared in the scenario:

| `mock_mode` | Behaviour |
|---|---|
| `off` (default) | Everything is forwarded; rules are ignored |
| `stub` | A request a rule matches is answered by it; the rest is forwarded upstream |
| `only` | Every request is answered by a rule or refused with `501 mock_no_match`. Nothing is forwarded, so no upstream (`--remote-server`) is needed |

An `HttpMock` phase installs a rule and is done at once; the phase only says *when* the backend's behaviour changes. A rule stays active through later phases until a rule with the same action name replaces it, an `HttpMockClear` phase removes it (`rules: <name>` or a list; no `rules` removes all), or the run ends. The newest rule that matches answers, so a scene can go healthy, then 503, then healthy again.

| Parameter of `HttpMock` | Meaning |
|---|---|
| `match_method`, `match_path` | Which requests (`match_path` is a `*`/`?` glob) |
| `match` | Rhai, must return `true`; same scope as `script` |
| `status` (200), `headers`, `body` | A fixed reply. A `content-type` is guessed from the body when not given |
| `body_file` | A file of the file store as the body (instead of `body`) |
| `script` | Rhai that builds the reply and returns `#{status, headers, body}`; a map or array body is sent as JSON |
| `delay` | Wait before answering, e.g. `3s` |
| `times` | Answer this many requests, then stop matching (so the next rule answers) |
| `patch` | Rhai that edits the **upstream's** reply instead of replacing it: the request is forwarded as usual and the script changes `response` (`status`, `headers`, `body`: a map or array for JSON, else text) before the node gets it. Needs `mock_mode: stub`; cannot be combined with `script`, `body`, `body_file` or `status`; several patches run oldest first. A failing patch answers `500 mock_script_error` rather than the unedited reply |

Example, a backend whose polling interval is too long for a test: `patch: 'if type_of(response.body) == "map" && response.body.contains("settings") { response.body.settings.interval = 60; }'`. A patched exchange is captured with `patched: {rules}`, the reply as the node saw it, and an `x-moxidize-patched` header; a script sees the same variables as `script`, plus `response`.

A script sees `method`, `path`, `query`, `headers`, `body` (when JSON), `agent` (`id`, `hostname`, `os`, `arch`, `ip`, `tags`), `run` (`id`, `scene`, `phase`), `hit` (how many requests this rule has answered, this one included) and `state`, a map that survives between hits (`if hit <= 2 { #{status: 503} } else { ... }`). `${variable}` references in rule parameters are expanded from the run's variables before the run starts (names that are not variables, such as a Rhai interpolation, are left alone). A script error answers `500 mock_script_error` naming the rule and is recorded. Rules are checked when the run starts: a bad `mock_mode`, a script that does not compile, or `HttpMock` phases in a run whose mode is `off` refuse the run.

Mocked exchanges are recorded like any other, with `mock: {rule, hit}` in the capture and an `x-moxidize-mock` header on the reply, and `HttpRequest`/`HttpResponse` expectations see them.

**Which node sent a request.** By default the source address decides, which fails behind NAT, behind the application's own proxy, and when two runs share an address. A scenario can declare `attribution_script` (Rhai, in `parameters`): it sees `method`, `path`, `query`, `headers`, `body` and `peer_ip`, and returns `()` (not this run's request) or `#{agent: <id, hostname or IP>, session: <key>}`. Every running run with a script is asked; a run can only claim its own agents. A `session` key is remembered (as a digest) for the run, so a later request that only carries it, such as a token, is recognised by `#{session: headers["x-client-id"]}`. The outcome:

1. Exactly one run claims the request: it is that run's, from that agent (`attribution.method` is `script` or `session` in the capture).
2. Several runs claim it: `409 ambiguous_attribution`, recorded. A request is never answered for the wrong run.
3. No run claims it: the source address decides (`attribution.method: ip`). If that agent is in several runs that mock, that is also a `409`.
4. Still unknown: the usual `unknown_client` policy.

`scenarios/http_mock.yaml` is a complete example (healthy backend, heartbeats failing twice, a slow backend for one node only).



## Running the server

Configuration is read from environment variables at start (`/etc/moxidize/moxidize.env` for the packaged service; `server/moxidize.env.example` is annotated). A bad value is reported together with every other one, not one at a time.

| Variable | Meaning |
|---|---|
| `SERVER_ADDRESS`, `SERVER_PORT` | Listener (default `0.0.0.0`; the port falls back to the compile-time one) |
| `MOXIDIZE_TLS_CERT`, `MOXIDIZE_TLS_KEY` | Certificate chain and key for the main listener instead of the compile-time pair |
| `MOXIDIZE_DATA_DIR` | Root of everything the server writes (default: the current directory; the packaged unit sets `/var/lib/moxidize`) |
| `SCENARIOS`, `MOXIDIZE_PROFILES_DIR`, `MOXIDIZE_LOG_DIR` | Scenario files, profiles and per-agent logs |
| `ADMIN_USER` + `ADMIN_PASSWORD`, or `CREDENTIALS_FILE` | The login store (without either, the server starts but rejects every login; re-read on SIGHUP on Linux). `ADMIN_USERS` lists the user names that get the Admin role |
| `MOXIDIZE_RUNS_DIR`, `MOXIDIZE_RUN_RETENTION_DAYS` | Evidence bundles of finished runs and how long they are kept (default 90 days, `0` forever) |
| `MOXIDIZE_PROXY_*` | The HTTP proxy, see [Http interception](#http-interception-expectations-and-mocking) |
| `MOXIDIZE_PROXMOX_*` | The VM pool for fresh machines, see [below](#fresh-machines-a-proxmox-ve-pool-of-snapshot-vms) |
| `RUST_LOG`, `LOG_FORMAT=json` | Logging |

### Where the server keeps things

Everything the server writes hangs off one data directory, `MOXIDIZE_DATA_DIR` (default: the current directory; the packaged service sets `/var/lib/moxidize`). Logs and scenarios have their own settings because they usually live elsewhere.

```
/etc/moxidize/moxidize.env            configuration (see moxidize.env.example), root:moxidize 640
/etc/moxidize/proxmox.env             optional: the VM pool settings and token, root:moxidize 640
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

### Fresh machines: a Proxmox VE pool of snapshot VMs

A scene with `execution: { requires_fresh_machine: true }` must run on a machine no earlier run has touched. With a pool configured, the server keeps a list of Proxmox VE VMs, each with a moxidize agent enrolled in a snapshot. For every fresh scene it rolls one VM back to that snapshot, starts it, waits for its agent to reconnect and gives that agent every task of the scene: all its phases, its `scene_preparation` tasks and, for the last scene, the cleanup. When the scene is over it stops the VM; the next fresh scene, of this run or another, starts again from the snapshot. A fresh `Broadcast`, `Iterate` or `Percentage` scene gets one VM per target.

| Variable | Meaning |
|---|---|
| `MOXIDIZE_PROXMOX_URL` | The API, `https://host:8006` (no path) |
| `MOXIDIZE_PROXMOX_TOKEN_ID`, `MOXIDIZE_PROXMOX_TOKEN_SECRET` | An API token, `user@realm!name` and its secret. Never logged, never in an error or a bundle. It needs to read the listed VMs' status, start and stop them and roll them back (`VM.Audit`, `VM.PowerMgmt`, `VM.Snapshot.Rollback`) |
| `MOXIDIZE_PROXMOX_NODE` | The node the VMs are on |
| `MOXIDIZE_PROXMOX_VMS` | The allowlist: `vmid:agent-hostname` pairs, comma separated, e.g. `3001:win10-a,3002:win11-a,1001:el8-a` |
| `MOXIDIZE_PROXMOX_SNAPSHOT` | The snapshot every VM is rolled back to (default `Init`) |
| `MOXIDIZE_PROXMOX_AGENT_TIMEOUT` | Seconds (`600`, or `10m`) allowed for the rollback and start, and then again for the agent to reconnect; a leased agent not heard from that long also fails the scene (default 600) |
| `MOXIDIZE_PROXMOX_MAX_LEASE` | Longest a scene may hold a VM (`4h` by default, `0` for no limit); then its remaining tasks fail and the VM is released |
| `MOXIDIZE_PROXMOX_MAX_VMS` | Most pool VMs leased at once across all runs (`0` or unset: no limit). It holds back per-machine scenes (their machines wait for a VM to be released); a lock-step scene takes the VMs it needs regardless |
| `MOXIDIZE_PROXMOX_CA_FILE` | Trust only this CA for the API (for instance the node's `pve-root-ca.pem`; its certificate must name the host in the URL) |
| `MOXIDIZE_PROXMOX_INSECURE` | `true`: do not check the API's certificate (opt-in, logged at start). Without this or a CA file the public roots are used |

The pool is on only when the URL, both token values, the node and the VM list are set; setting only some of them, a malformed pair or a VM id or hostname listed twice stops the server at start. The packaged unit also reads `/etc/moxidize/proxmox.env`, so the token can live in a file of its own. The server never touches a VM outside the list, and calls the API without any proxy from the environment.

**The snapshot.** Install the moxidize agent on the VM, let it enroll (its token is part of the snapshot) and leave it idle, with no task or run in progress. Shut the VM down cleanly and take a disk-only snapshot (no RAM) with the same name on every VM. After a rollback the server starts the VM and the agent connects as it does at boot. VM names do not matter: the list maps each VM id to the hostname its agent registers with, compared case-insensitively. Between leases a VM stays stopped and its agent shows as disconnected; a pool VM's agent never gets any work but its own lease's, even while it runs.

**Scheduling.** A VM is leased only for a run's active scene, and only one whose agent fits the scene (OS, targets, laboratory slots); a VM whose agent never registered is tried and checked when its agent appears, and one that turns out not to fit is stopped and another tried. A scene gets all the VMs it needs at once or none, so two runs never hold part of what the other waits for; while not enough fitting VMs are free the scene waits, holding nothing, and the VMs it waits for are not given to the runs served after it. Runs are served in this order: first a run that already holds part of its scene (a VM given back because its agent did not fit, a lease from before a restart), then higher `priority`, then older. A scene on several machines is expanded over the pool VMs whose agent has registered at least once: start each VM once before its first such run; when none matches, the run is refused at start. The VM is recognised by its agent's hostname, so the pool relies on no other machine using it. What is guaranteed: while the leased agent is connected, its lease, reservations and tasks never move, and an agent that registers with the same hostname meanwhile is logged as a warning and never gets them, even after the leased agent drops; an agent that disconnects briefly (a restart, a reboot during an install) gets its lease back when it returns. Only if the leased agent stays away longer than half of `MOXIDIZE_PROXMOX_AGENT_TIMEOUT` does the lease move to another agent id with that hostname that fits the scene (the VM re-enrolled); if none appears by the full timeout, the scene fails. If no VM of the list can ever fit, the scene's tasks fail saying so. A failed rollback, an agent that does not reconnect in time or a leased agent that goes silent fails the scene's remaining tasks with the reason and stops the VM (a `critical` phase aborts the run as usual). Stopping or aborting a run stops its VMs. Leases are kept in the database: after a server restart the pool rolls back again a VM it was resetting and gives a VM still waiting for its agent a new timeout. Laboratory slots and the file check at start count the pool's VMs even while they are stopped. Known limits: a run started by a version trigger skips the checks made at start (a fresh multi-machine scene without a pool or without a registered pool VM that matches); a hypervisor call that crashes is retried every round until the lease's maximum hold time.

**Per-machine scenes.** A fresh `Broadcast` (or `Percentage`) scene on the pool runs each machine on its own by default, so one run can cover many machines without holding all their VMs. Each machine's copies of the scene's tasks form a *lane* with its own cursor: its VM is leased when the machine can start, released as soon as the machine's tasks of the scene are done, and the machine goes on to the next scene (a new rollback) without waiting for the others. Lanes never wait for a VM another lane of the run holds, so they cannot deadlock each other; one that finds its VM busy or a cap reached waits holding nothing. `execution.max_parallel: N` limits how many machines of a scene run at once and `MOXIDIZE_PROXMOX_MAX_VMS` limits the VMs leased at once overall. An ordinary scene still waits for every machine of the scenes before it, and a lane never starts before the ordinary tasks of an earlier scene are done. Mock rules a lane installs answer that machine only, and its expectations only see traffic since its VM was leased. `execution.per_machine: false` keeps the scene in lock-step (all its VMs together, each phase waits for the slowest machine); `Iterate` scenes always do.

**Without a pool** fresh scenes go to a `VmSpawner` exactly as before the pool existed: for every fresh phase task still waiting the spawner is asked for a VM (as capacity allows), and the next executor that registers gets that task. Only the phases are fresh: the scene's preparation and cleanup tasks follow the spawned VM through the scene binding only when no regular executor that fits the scene is connected; otherwise one of those takes a preparation task first, binds the scene and the fresh phases never run. That path suits a single-phase fresh scene with no other fitting agent connected; with several phases it can start more VMs than the scene uses. A fresh scene that runs on several machines (`Broadcast`, `Iterate`, `Percentage` over targets) is refused at start, since it would wait forever. **With `--ignore-fresh`** a run leases no VM: its scenes run on the regular agents, never on a pool VM.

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


### Reports

`moxidize-cli report` prints the report of the latest run (`--run <id>` for another) as Markdown (default), `--format json`, or `--format template --template <file.hbs>` with a Handlebars template; the same data is in each run's evidence bundle (see [Run evidence](#run-evidence)).

## Running an agent

The agent has no configuration file: the server address, its CA certificate and the enrolment token are compiled in (see [Building](#building)). Its state lives in a working directory, `/opt/moxidize` on Linux and `C:\ProgramData\Moxidize` on Windows: the agent's database, its token (`agent.token`) and the temporary folders of its actions. The variables below are read at run time, from the environment of the service or process (for a systemd unit, an `Environment=` line or an `EnvironmentFile=`).

| Variable | Meaning |
|---|---|
| `MOXIDIZE_TOKEN` | The agent's token (with its `Agent::` prefix), used instead of `agent.token`. Without either, the agent registers with the compiled-in enrolment token and saves the token it is given to `agent.token` |
| `MOXIDIZE_CA_CERT` | Path of a PEM CA certificate to trust instead of the compiled-in one. If it is not set or cannot be read, `~/.moxidize/ca.crt` (`HOME`, or `USERPROFILE` on Windows) is tried next, then the compiled-in certificate |
| `AGENT_BUILDER_COMMANDS` | `Builder` role: named build commands as `name=command\|\|other-name=command`. Used only when the role configuration on the server defines none. A command runs with `SOURCE_DIR` and `OUTPUT_DIR` set and must leave the artifact in `OUTPUT_DIR`; a build is stopped after an hour |
| `AGENT_VM_SPAWN_COMMANDS` | `VmSpawner` role without libvirt (always the case on Windows): shell commands that create a VM, as `template-id=command\|\|other-template=command`, where `{template_id}` and `{requested_os}` are replaced. Used only when libvirt is not found and the role configuration defines no spawn templates |
| `AGENT_VM_MAX` | `VmSpawner` role with libvirt: how many VMs the agent may hold at once. A positive whole number; the default, and the value used when this one is invalid (with a warning in the log), is 8 |

### VM spawner with libvirt

A `VmSpawner` agent on Linux uses libvirt; a Windows agent has no hypervisor backend and always spawns VMs with commands. The Linux agent checks for libvirt when it registers and when it spawns a VM, and remembers the answer; a failed check is repeated after a minute. A host without libvirt falls back to `AGENT_VM_SPAWN_COMMANDS` or the spawn templates of its role.

- **Linux (libvirt).** Needs `virsh` and `virt-clone` (package `virtinst`), and a user that can reach `qemu:///system`: root, or a member of the `libvirt` group. A template is a defined domain, shut off, whose name is the template id. A VM is made with `virt-clone --auto-clone` and named `mox-<template>-<8 hex digits>`; if it cannot be started it is removed with its disks.
- **Names and limits.** A template id is plain name characters (letters, digits, `.`, `_` and `-`, at most 64, not starting with `-` or `.`). The agent lists, counts, snapshots, restores and removes only VMs whose name starts with `mox-`, so a machine's own VMs are never touched or counted against `AGENT_VM_MAX`. Every `virsh` and `virt-clone` call has a time limit (60 seconds, 30 minutes for a copy of disks), and deprovisioning, restoring and status reports run on a worker thread, so a hung hypervisor does not stop the agent from answering the server.

## Building<a id="building"></a>

The project uses a cargo alias, `xtask`, to build and package every component.

### Preparation

The server's address and certificates are compiled into the agent and the CLI, and the server has compile-time defaults too (it can override them at run time, see [Running the server](#running-the-server)). Create `.cargo/config.toml` at the repository root:

```toml
[env]
CA_CERT = "../../.cargo/myCA.pem"
SERVER_CERTIFICATE = "../../.cargo/certs.crt"
SERVER_KEY = "../../.cargo/key.key"
SERVER_PORT = "443"
SERVER_ADDRESS = "security.com"
MOXIDIZE_ENROLL_TOKEN = ""        # the agent's enrolment token (see Quick start)

[alias]
xtask = "run --package xtask --"
```

The paths are resolved relative to the crate being compiled. The same variables in the environment work instead of the file; building for tests only needs any certificate. A throwaway CA and a server certificate whose name matches `SERVER_ADDRESS`:

```
openssl genrsa -out myCA.key 2048
openssl req -x509 -new -nodes -key myCA.key -sha256 -days 3650 -out myCA.pem -subj "/CN=Moxidize Test CA"
openssl genrsa -out key.key 2048
openssl req -new -key key.key -out server.csr -subj "/CN=security.com"
printf 'subjectAltName=DNS:security.com\n' > server.ext
openssl x509 -req -in server.csr -CA myCA.pem -CAkey myCA.key -CAcreateserial -out certs.crt -days 3650 -sha256 -extfile server.ext
```

`myCA.pem` is `CA_CERT`, `certs.crt` is `SERVER_CERTIFICATE` and `key.key` is `SERVER_KEY`. Use a real CA for anything that is not a lab.

A bare `cargo build` or `cargo check` only covers the agent and `common`: use `--workspace` for everything.

### Build everything

`cargo xtask build-full --target-dir "<dir>"` writes the agent, server and CLI to `<dir>/Agent`, `<dir>/Server` and `<dir>/User` (no installer). `build-agent`, `build-server` and `build-user` build one of them. `build-agent --no-service` produces a stand-alone executable for local testing instead of the windows service or systemd variant. Other options: `--architecture {x64,x86,arm64}`, `--target-os {windows,linux,macos}`, `--version`, `--language` and, on Windows, `--sign` with its certificate flags.

On Windows the x64 and x86 agents are built for Windows 7: xtask installs a pinned nightly toolchain with `rust-src` and builds the `x86_64-win7-windows-msvc` and `i686-win7-windows-msvc` targets with `-Z build-std`, because the stable standard library needs Windows 8. ARM64, the server and the CLI use stable. When bumping `windows*`, `ring`, `getrandom`, `cc` or the nightly date, check the agent's import table (`dumpbin /imports`) for Windows 8+ imports such as `api-ms-win-core-synch-l1-2-0.dll`, `ProcessPrng` or `GetSystemTimePreciseAsFileTime`.

### Installers

`cargo xtask build-installer --target-dir "<dir>"` builds the package format of the host:

- **Windows:** the agent's MSI, with [WiX v3](https://wixtoolset.org/docs/wix3/) and `cargo-wix` installed.
- **Linux:** `.deb` and `.rpm` for the agent, server and CLI, with `cargo install cargo-deb cargo-generate-rpm`. They come from the `[package.metadata.deb]` and `[package.metadata.generate-rpm]` sections of each crate. The agent and the server install and enable a systemd service (units under `agent/debian/`, `agent/rpm/`, `server/debian/`, `server/rpm/`).

### Server package only

`build-installer` also builds the agent and CLI packages. To package just the server (the usual case when updating a deployed server), build it on a Linux host that has the toolchain and the `[env]` settings from [Preparation](#preparation), from the repository root:

```
cargo install cargo-deb                          # once; add cargo-generate-rpm for an .rpm
cargo xtask build-server --target-dir /abs/path/target --target-os linux
(cd server && CARGO_TARGET_DIR=/abs/path/target cargo deb --no-build --target x86_64-unknown-linux-gnu)
find /abs/path/target -path '*/debian/moxidize-server_*.deb'
```

(Use `aarch64-unknown-linux-gnu` instead of `x86_64-unknown-linux-gnu` for `--architecture arm64`.) For an `.rpm`, run `cargo generate-rpm --target x86_64-unknown-linux-gnu --payload-compress gzip` in `server/` with the same `CARGO_TARGET_DIR`; EL7 cannot read the default zstd payload. The package version is `[workspace.package] version` in `Cargo.toml`, or `--version` on `build-server`/`--deb-version` on `cargo deb`.

Things that decide whether the package works:

- `xtask` must run from the repository root, because it finds `server/` from the current directory. Cargo runs inside `server/`, so give `--target-dir` as an absolute path: the default `./target` ends up as `server/target`.
- `SERVER_CERTIFICATE`, `SERVER_KEY` and `SERVER_PORT` are read when the server compiles, and the build fails without them. Relative paths in `.cargo/config.toml` resolve from `server/`, so prefer absolute ones. They are only defaults: the deployed server can override them at run time (see [Running the server](#running-the-server)), so a certificate change does not need a rebuild. `SERVER_ADDRESS`, `CA_CERT` and `MOXIDIZE_ENROLL_TOKEN` are for the agent and the CLI: the server build does not need them.
- Build on the machine type that will run the package, or at least on one with the same glibc or older: the server is linked dynamically (`depends = "$auto"`), unlike the musl agent. A server installed from an earlier package keeps its data in `/var/lib/moxidize` and its settings in `/etc/moxidize/moxidize.env`; the package only adds `moxidize.env.example`.
- Install with `dpkg -i moxidize-server_<version>_<arch>.deb`. The package enables and starts the `moxidize-server` systemd unit, so installing on a running server restarts it and drops the agent connections until they reconnect. Take a `backup-db` first (see [Command line](#command-line)).
- Do not run `moxidize-server --version` to check what is installed: it has no such flag and starts a second server. Use `dpkg -l moxidize-server` or `systemctl status moxidize-server`.

## Command line

`moxidize-cli` without arguments opens the TUI (agent and app logs, scenario control, reports). With a command it runs once and exits, which is what scripts and CI use. `--json` prints the response as JSON.

| Area | Commands |
|---|---|
| Access | `login`, `create-api-key --label <l> --role <tester\|admin\|builder\|vm-spawner\|version-detector>`, `create-agent-token`, `create-enrollment-token` |
| Agents | `list-agents`, `remove-agent --id <id>` |
| Check (offline) | `validate <dir> [--profiles <dir>] [--json]` |
| Scenarios | `list-scenarios`, `list-test-scenarios`, `create-scenario --id <id> --base-id <scenario>`, `reload` (re-reads scenarios and profiles and reports the files it skipped), `list-profiles` |
| Runs | `run`, `start-scenario`, `start-scenario-all-labs`, `list-runs`, `stop-run --id <id>`, `stop-scenario` |
| Evidence | `report`, `archive`, `export --run <id> -o out.tgz`, `history`, `compare <a> <b>`, `flaky` |
| Logs | `agent-logs`, `agent-logs-all`, `app-logs`, `app-logs-all`, `stop-agent-logs`, `stop-app-logs` |
| Server | `backup-db --name <name>` |

`run` is the general form:

```
moxidize-cli run --id "Versioned Install" --lab linux --profile release-1.3.0 --profile eu \
                 --param wait_duration=240s --var version=1.3.1 --remote-server http://10.0.0.5:29080
moxidize-cli run --inline "Install,ServiceIsRunning,Uninstall"      # no scenario file
```

For CI, `--wait` blocks until the run finishes and sets the exit code: 0 the run passed, 1 it failed or was aborted, 2 `--timeout` (default `3600s`; `90s`, `30m`, `2h`) elapsed first. Polling retries through transient server or network errors until the timeout. `--junit <file>` then writes the run's `junit.xml` (with several `--lab`, one numbered file per run; `moxidize-cli run --lab a --lab b --wait --junit out.xml` writes `out.1.xml`, `out.2.xml`). `--json` prints one `{"run_id", "outcome"}` line per run.

```
moxidize-cli run --id "Upgrade Retain" --var previous_version=1.2.0 --var version=1.3.0 --wait --timeout 45m --junit upgrade.xml
echo $?     # 0 pass, 1 fail/abort, 2 timeout
```

A CI job should not `login`: a login session lasts 24 hours and needs a password. Create an API key once (as an admin, `moxidize-cli create-api-key --label ci-runner --role tester`; the label is the user the key acts as, so runs it starts are recorded with `started_by: ci-runner`) and give it to the job in `MOXIDIZE_API_KEY`, which takes precedence over the session token file. The key never expires and is kept in the server's `tokens.json`, so store it as a CI secret. A `tester` key can run, stop its own runs and read evidence; admin actions (`reload`, `backup-db`, `remove-agent`, creating tokens) are refused. `MOXIDIZE_TOKEN` is the agent's variable and does not apply to the CLI.

`--ignore-fresh` (on `run` and `start-scenario`) clears `requires_fresh_machine` on every scene for that run only, so a scenario written for a VM pool can run on static agents. The stored scenario is untouched and the run records `ignore_fresh: true` in `run.json`, its summary and the history line. Such a run never leases a VM of the [pool](#fresh-machines-a-proxmox-ve-pool-of-snapshot-vms), and pool VMs never run its scenes: it needs regular agents.

`validate` needs no server and no login, so it fits a pre-commit hook or a CI step: it loads every scenario under `<dir>` (multi-file groups included) with the same loader the server uses and checks action names, the parameters each built-in action requires and `${name}` references; with `--profiles` it also loads the profiles and reports, per profile, which `required_variables` it does not provide (information only: a run combines several profiles and `--var`). Without `--profiles` a scenario with `required_variables` only gets a warning. Output lists `file: level: message` on stdout and ends with a count; the exit code is 0 without errors and 1 with any; `--json` prints `{"ok", "scenarios_checked", "profiles_checked", "diagnostics": [{"level", "file", "message"}]}` instead. It prints names only, never variable values.

`--lab` repeats for parallel runs, `--profile` repeats (later wins, `--param` and `--var` win over everything) and `--remote-server` points the proxy at a backend for this run. Stream logs with `--timeout-secs` to bound the time and `--max-events` to cap the lines, e.g. `moxidize-cli agent-logs --agent agent-01 --timeout-secs 30`.

## Development

```
cargo check --workspace
cargo test --workspace            # needs the compile-time variables above; any certificate will do
cargo test -p moxidize-server     # or -p moxidize-agent, -p moxidize-core, -p moxidize-cli
```

`cargo xtask testing` only runs the agent's tests; use `cargo test --workspace` as the gate. `AGENTS.md` and `CLAUDE.md` describe the architecture rules (the actor, controller and service split in the server; platform code side by side as `win.rs` and `linux.rs` in the agent) and the checks to run when a package or artifact name changes. Moxidize is product-agnostic: samples use placeholders (`myapp`, `/api/...`), and the scenarios for a given product live in that product's test repository.
