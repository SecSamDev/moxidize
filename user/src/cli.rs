use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use moxidize_core::api::user_actions::{
    CreateScenario, LogSubscription, QuickRunConfig, StartScenario, UserAction, UserActionResponse,
};

use crate::{
    output::{persist_report, persist_report_json, persist_report_with_template, result_to_string},
    transport::{process_message, send_action, WsClient},
};

#[derive(clap::ValueEnum, Clone, Debug, Default)]
pub enum ReportFormat {
    #[default]
    Markdown,
    Json,
    Template,
}

#[derive(clap::ValueEnum, Clone, Debug, Default)]
pub enum ApiKeyRole {
    #[default]
    Tester,
    Admin,
    Builder,
    VmSpawner,
    VersionDetector,
}

impl ApiKeyRole {
    pub fn as_wire_str(&self) -> &'static str {
        match self {
            Self::Tester => "tester",
            Self::Admin => "admin",
            Self::Builder => "builder",
            Self::VmSpawner => "vm_spawner",
            Self::VersionDetector => "version_detector",
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "moxidize-cli",
    about = "Moxidize user interface (TUI + command mode)"
)]
pub struct Cli {
    #[arg(long, global = true, help = "Print command responses as JSON")]
    pub json: bool,
    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    Login {
        #[arg(long)]
        username: String,
        #[arg(long)]
        password: Option<String>,
    },
    CreateApiKey {
        #[arg(long, help = "Human-readable label for the key (e.g. 'ci-runner')")]
        label: String,
        #[arg(long, value_enum, default_value_t = ApiKeyRole::Tester)]
        role: ApiKeyRole,
    },
    CreateAgentToken {
        #[arg(
            long,
            help = "Agent's system UUID: 'cat /etc/machine-id' on Linux, \
            '(Get-CimInstance Win32_ComputerSystemProduct).UUID' on Windows"
        )]
        agent_id: String,
        #[arg(long, value_enum, default_value_t = ApiKeyRole::Tester)]
        role: ApiKeyRole,
    },
    CreateEnrollmentToken {
        #[arg(long, value_enum, default_value_t = ApiKeyRole::Tester)]
        role: ApiKeyRole,
        #[arg(
            long,
            help = "Maximum number of agents that may self-enroll with this token (unlimited if omitted)"
        )]
        max_uses: Option<u32>,
        #[arg(
            long,
            help = "Lifetime of the enrollment token in seconds (never expires if omitted)"
        )]
        expires_in_secs: Option<i64>,
    },
    /// Check scenario (and profile) files offline: no server, no login. Exit code 0 when
    /// there are no errors, 1 otherwise; `--json` prints the result as JSON.
    Validate {
        #[arg(value_name = "DIR", help = "Directory with the scenario files")]
        dir: std::path::PathBuf,
        #[arg(
            long,
            value_name = "DIR",
            help = "Directory with profile files to check too"
        )]
        profiles: Option<std::path::PathBuf>,
        #[arg(
            long,
            help = "Print every scene's flat phase list (phase groups expanded) instead of validating, to compare two versions of the scenario files with diff"
        )]
        phases: bool,
    },
    ListAgents,
    RemoveAgent {
        #[arg(long)]
        id: String,
    },
    ListScenarios,
    ListTestScenarios,
    /// The profiles the server offers (sets of values such as a product version), with their values.
    ListProfiles,
    StartScenario {
        #[arg(long)]
        id: String,
        #[arg(long)]
        lab: Option<String>,
        #[arg(
            long,
            value_name = "NAME",
            help = "Profile to apply (repeatable; later ones win)"
        )]
        profile: Vec<String>,
        #[arg(
            long,
            help = "Ignore requires_fresh_machine on every scene, for this run only"
        )]
        ignore_fresh: bool,
    },
    StartScenarioAllLabs {
        #[arg(long)]
        id: String,
    },
    Run {
        #[arg(long, help = "Scenario ID to run")]
        id: Option<String>,
        #[arg(
            long,
            help = "Inline YAML scenario or comma-separated action names (e.g. 'Install,StartService')"
        )]
        inline: Option<String>,
        #[arg(long, help = "Lab ID to run against (repeatable for parallel runs)")]
        lab: Vec<String>,
        #[arg(
            long,
            value_name = "NAME",
            help = "Profile to apply, e.g. a product version or an environment (repeatable; later ones win, --param/--var win over all)"
        )]
        profile: Vec<String>,
        #[arg(
            long,
            value_name = "KEY=VALUE",
            help = "Parameter override (repeatable)"
        )]
        param: Vec<String>,
        #[arg(
            long,
            value_name = "KEY=VALUE",
            help = "Variable override (repeatable)"
        )]
        var: Vec<String>,
        #[arg(
            long,
            value_name = "HOST:PORT|URL",
            help = "Server the moxidize proxy forwards this run's traffic to \
            (overrides the scenario's remote_server). Use http://host:port for plain HTTP"
        )]
        remote_server: Option<String>,
        #[arg(
            long,
            help = "Wait until the run finishes. Exit code 0 when it passes, 1 when it fails or is aborted, 2 on --timeout"
        )]
        wait: bool,
        #[arg(
            long,
            help = "Ignore requires_fresh_machine on every scene, for this run only (static agents without a VM pool)"
        )]
        ignore_fresh: bool,
        #[arg(
            long,
            value_name = "DURATION",
            default_value = "3600s",
            help = "With --wait: give up after this long, e.g. 90s, 30m, 2h"
        )]
        timeout: String,
        #[arg(
            long,
            value_name = "FILE",
            help = "With --wait: write the run's junit.xml here (one file per run, numbered, when several labs are given)"
        )]
        junit: Option<std::path::PathBuf>,
    },
    StopScenario,
    ListRuns,
    StopRun {
        #[arg(long)]
        id: String,
    },
    /// Stop the runs still `Running` after N seconds (only those you may stop)
    StopStale {
        #[arg(long, default_value_t = 3600)]
        older_than_secs: u64,
    },
    Reload,
    CreateScenario {
        #[arg(long)]
        id: String,
        #[arg(long)]
        base_id: String,
    },
    AgentLogs {
        #[arg(long)]
        agent: String,
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    AgentLogsAll {
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    StopAgentLogs,
    AppLogs {
        #[arg(long)]
        agent: String,
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    AppLogsAll {
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    StopAppLogs,
    BackupDb {
        #[arg(long)]
        name: String,
    },
    /// List archived runs (evidence bundles). Unlike `list-runs` these outlive the run.
    Archive,
    /// Download a run's evidence bundle (report, run.json, traffic captures, checksums).
    Export {
        #[arg(long, help = "Run ID, as shown by `archive`")]
        run: String,
        #[arg(long, short, help = "Output file (default: <run>.tar.gz)")]
        output: Option<String>,
    },
    /// Archived runs with outcome, trigger and duration, filtered. Newest first.
    History {
        #[arg(long, help = "Only this scenario")]
        scenario: Option<String>,
        #[arg(long, help = "Only this status: pass, fail, partial or incomplete")]
        status: Option<String>,
        #[arg(long, default_value_t = 20, help = "Most recent runs to show")]
        limit: usize,
    },
    /// Scene-by-scene difference between two archived runs.
    Compare {
        #[arg(help = "Baseline run ID")]
        a: String,
        #[arg(help = "Run ID to compare against the baseline")]
        b: String,
    },
    /// Scenes that both passed and failed over the last runs of a scenario.
    Flaky {
        #[arg(long, help = "Only this scenario")]
        scenario: Option<String>,
        #[arg(long, default_value_t = 20, help = "Runs per scenario to look at")]
        last: usize,
    },
    Report {
        #[arg(long)]
        run: Option<String>,
        /// Output format: markdown (default), json, template
        #[arg(long, value_enum, default_value_t = ReportFormat::Markdown)]
        format: ReportFormat,
        /// Path to a Handlebars (.hbs) template file (used with --format template)
        #[arg(long)]
        template: Option<String>,
    },
}

/// The archive listing as a table, newest first (the server already orders it).
pub fn format_archive_table(entries: &[serde_json::Value]) -> String {
    if entries.is_empty() {
        return "No archived runs.\n".to_string();
    }
    let mut out = String::from("RUN ID\tSCENARIO\tSTATUS\tAGENTS\tEXCHANGES\n");
    for e in entries {
        let text = |k: &str| e.get(k).and_then(|v| v.as_str()).unwrap_or("-").to_string();
        let agents = e
            .get("agents")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let exchanges = e.get("exchanges").and_then(|v| v.as_u64()).unwrap_or(0);
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            text("run_id"),
            text("scenario"),
            text("status"),
            agents,
            exchanges
        ));
    }
    out
}

/// The profiles the server offers, one block each; credential-like values arrive masked.
pub fn format_profiles(profiles: &[moxidize_core::api::ProfileSummary]) -> String {
    if profiles.is_empty() {
        return "No profiles. Put <name>.yaml files in the server's profiles directory and run `reload`.\n"
            .to_string();
    }
    let mut out = String::new();
    for p in profiles {
        out.push_str(&format!("- {}", p.name));
        if !p.description.is_empty() {
            out.push_str(&format!(": {}", p.description));
        }
        out.push('\n');
        if !p.extends.is_empty() {
            out.push_str(&format!("    extends: {}\n", p.extends.join(", ")));
        }
        for (k, v) in &p.variables {
            out.push_str(&format!("    {k} = {v}\n"));
        }
        if !p.parameters.is_empty() {
            out.push_str(&format!("    parameters: {}\n", p.parameters.join(", ")));
        }
    }
    out
}

/// What a scenario reload did: how many are available and which files were skipped.
pub fn format_reload_outcome(outcome: &moxidize_core::api::ReloadOutcome) -> String {
    let mut out = if outcome.kept_previous {
        format!(
            "Reload failed: nothing could be loaded, keeping the {} scenario(s) already loaded\n",
            outcome.loaded
        )
    } else {
        format!("Reloaded {} scenario(s)\n", outcome.loaded)
    };
    if !outcome.errors.is_empty() {
        out.push_str(&format!("{} file(s) skipped:\n", outcome.errors.len()));
        for e in &outcome.errors {
            out.push_str(&format!("  {}: {}\n", e.file, e.message));
        }
    }
    if outcome.profiles_loaded > 0 || !outcome.profile_errors.is_empty() {
        out.push_str(&format!(
            "{} profile(s) available\n",
            outcome.profiles_loaded
        ));
    }
    if !outcome.profile_errors.is_empty() {
        out.push_str(&format!(
            "{} profile file(s) skipped:\n",
            outcome.profile_errors.len()
        ));
        for e in &outcome.profile_errors {
            out.push_str(&format!("  {}: {}\n", e.file, e.message));
        }
    }
    out
}

/// File name for an exported bundle: `<run>.tar.gz` with path separators neutralised.
pub fn export_file_name(run: &str) -> String {
    let safe: String = run
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.tar.gz")
}

fn entry_text(e: &serde_json::Value, k: &str) -> String {
    e.get(k).and_then(|v| v.as_str()).unwrap_or("-").to_string()
}

fn entry_num(e: &serde_json::Value, k: &str) -> u64 {
    e.get(k).and_then(|v| v.as_u64()).unwrap_or(0)
}

/// The newest `limit` archive entries matching the filters (the server lists newest first).
pub fn filter_history(
    entries: &[serde_json::Value],
    scenario: Option<&str>,
    status: Option<&str>,
    limit: usize,
) -> Vec<serde_json::Value> {
    entries
        .iter()
        .filter(|e| scenario.map_or(true, |s| entry_text(e, "scenario") == s))
        .filter(|e| status.map_or(true, |s| entry_text(e, "status") == s))
        .take(limit)
        .cloned()
        .collect()
}

/// `profile-a+profile-b`, then `(version=1.2.0)` for the values the run got; `-` when none.
fn profiles_cell(e: &serde_json::Value) -> String {
    let names: Vec<&str> = e
        .get("profiles")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let values: Vec<String> = e
        .get("values")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("-")))
                .collect()
        })
        .unwrap_or_default();
    match (names.is_empty(), values.is_empty()) {
        (true, true) => "-".to_string(),
        (_, true) => names.join("+"),
        (true, false) => format!("({})", values.join(",")),
        (false, false) => format!("{} ({})", names.join("+"), values.join(",")),
    }
}

pub fn format_history_table(entries: &[serde_json::Value]) -> String {
    if entries.is_empty() {
        return "No matching runs.\n".to_string();
    }
    let mut out =
        String::from("RUN ID\tSCENARIO\tLAB\tPROFILES\tSTATUS\tTRIGGER\tSCENES\tTASKS\tDURATION\n");
    for e in entries {
        let trigger = e
            .get("trigger_version")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| entry_text(e, "trigger"));
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}/{}\t{} ok/{} failed\t{:.1}s\n",
            entry_text(e, "run_id"),
            entry_text(e, "scenario"),
            e.get("lab").and_then(|v| v.as_str()).unwrap_or("-"),
            profiles_cell(e),
            entry_text(e, "status"),
            trigger,
            entry_num(e, "scenes_passed"),
            entry_num(e, "scenes_total"),
            entry_num(e, "tasks_passed"),
            entry_num(e, "tasks_failed"),
            entry_num(e, "duration_ms") as f64 / 1000.0,
        ));
    }
    out
}

fn scene_statuses(e: &serde_json::Value) -> std::collections::BTreeMap<String, String> {
    e.get("scene_status")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("-").to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Scenes whose status differs between two runs, and scenes present in only one.
pub fn compare_runs(entries: &[serde_json::Value], a: &str, b: &str) -> Result<String, String> {
    let find = |id: &str| {
        entries
            .iter()
            .find(|e| entry_text(e, "run_id") == id)
            .ok_or_else(|| format!("run '{id}' is not in the archive (see `history`)"))
    };
    let (ra, rb) = (find(a)?, find(b)?);
    let (sa, sb) = (scene_statuses(ra), scene_statuses(rb));
    let mut out = format!(
        "{a}: {} ({})\n{b}: {} ({})\n",
        entry_text(ra, "status"),
        entry_text(ra, "scenario"),
        entry_text(rb, "status"),
        entry_text(rb, "scenario"),
    );
    let names: std::collections::BTreeSet<&String> = sa.keys().chain(sb.keys()).collect();
    let mut differences = 0;
    for name in names {
        let (x, y) = (sa.get(name), sb.get(name));
        if x != y {
            differences += 1;
            out.push_str(&format!(
                "  {name}: {} -> {}\n",
                x.map_or("(absent)", String::as_str),
                y.map_or("(absent)", String::as_str)
            ));
        }
    }
    if differences == 0 {
        out.push_str("No scene differs.\n");
    }
    Ok(out)
}

/// Scenes that flip between pass and fail over the last `last` runs of each scenario.
/// Returns `(scenario, scene, passes, failures)`.
pub fn flaky_scenes(
    entries: &[serde_json::Value],
    scenario: Option<&str>,
    last: usize,
) -> Vec<(String, String, usize, usize)> {
    let mut seen: std::collections::BTreeMap<String, usize> = Default::default();
    let mut counts: std::collections::BTreeMap<(String, String), (usize, usize)> =
        Default::default();
    for e in entries {
        let name = entry_text(e, "scenario");
        if scenario.map_or(false, |s| s != name) {
            continue;
        }
        let n = seen.entry(name.clone()).or_default();
        if *n >= last {
            continue;
        }
        *n += 1;
        for (scene, status) in scene_statuses(e) {
            let c = counts.entry((name.clone(), scene)).or_default();
            match status.as_str() {
                "pass" => c.0 += 1,
                "fail" => c.1 += 1,
                _ => {}
            }
        }
    }
    counts
        .into_iter()
        .filter(|(_, (p, f))| *p > 0 && *f > 0)
        .map(|((sc, scene), (p, f))| (sc, scene, p, f))
        .collect()
}

pub fn run_history_command(
    scenario: Option<String>,
    status: Option<String>,
    limit: usize,
    as_json: bool,
) -> Result<(), String> {
    let token = crate::auth::load_session_token()?;
    let entries = crate::transport::list_archive(&token)?;
    let shown = filter_history(&entries, scenario.as_deref(), status.as_deref(), limit);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&shown).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", format_history_table(&shown));
    }
    Ok(())
}

pub fn run_compare_command(a: String, b: String) -> Result<(), String> {
    let token = crate::auth::load_session_token()?;
    let entries = crate::transport::list_archive(&token)?;
    print!("{}", compare_runs(&entries, &a, &b)?);
    Ok(())
}

pub fn run_flaky_command(
    scenario: Option<String>,
    last: usize,
    as_json: bool,
) -> Result<(), String> {
    let token = crate::auth::load_session_token()?;
    let entries = crate::transport::list_archive(&token)?;
    let flaky = flaky_scenes(&entries, scenario.as_deref(), last);
    if as_json {
        let rows: Vec<_> = flaky
            .iter()
            .map(|(sc, scene, p, f)| {
                serde_json::json!({"scenario": sc, "scene": scene, "passed": p, "failed": f})
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?
        );
    } else if flaky.is_empty() {
        println!("No flaky scenes in the last {last} run(s).");
    } else {
        println!("SCENARIO\tSCENE\tPASSED\tFAILED");
        for (sc, scene, p, f) in flaky {
            println!("{sc}\t{scene}\t{p}\t{f}");
        }
    }
    Ok(())
}

pub fn run_archive_command(as_json: bool) -> Result<(), String> {
    let token = crate::auth::load_session_token()?;
    let entries = crate::transport::list_archive(&token)?;
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", format_archive_table(&entries));
    }
    Ok(())
}

pub fn run_export_command(run: String, output: Option<String>) -> Result<(), String> {
    if run.trim().is_empty() {
        return Err("--run must not be empty".into());
    }
    let token = crate::auth::load_session_token()?;
    let path = output.unwrap_or_else(|| export_file_name(&run));
    let bytes = crate::transport::export_run(&token, &run)?;
    std::fs::write(&path, &bytes).map_err(|e| format!("cannot write {path}: {e}"))?;
    println!("Wrote {} ({} bytes)", path, bytes.len());
    Ok(())
}

pub fn run_login_command(username: String, password: Option<String>) -> Result<(), String> {
    let final_password = match password {
        Some(v) => v,
        None => rpassword::prompt_password("Password: ")
            .map_err(|e| format!("failed to read password: {e}"))?,
    };

    let response = crate::transport::authenticate_user(&username, &final_password)?;
    crate::auth::save_session_token(&response.token)?;
    println!(
        "Login successful for user '{}' (expires in {} seconds)",
        response.user_id, response.expires_in
    );
    Ok(())
}

pub fn run_create_api_key_command(
    label: String,
    role: ApiKeyRole,
    as_json: bool,
) -> Result<(), String> {
    let session_token = crate::auth::load_session_token().map_err(|e| {
        format!(
            "No session token found. Run 'moxidize-cli login --username <admin-user>' first \
             (an Admin account is required to create API keys). (Details: {e})"
        )
    })?;

    let response = crate::transport::create_api_key(&session_token, &label, role.as_wire_str())
        .map_err(|e| match e {
            crate::transport::ApiKeyError::Forbidden => {
                "Server rejected the request (403). Your session may be expired or you're not \
                 logged in as an Admin. Run 'moxidize-cli login --username <admin-user>' and try again."
                    .to_string()
            }
            crate::transport::ApiKeyError::Other(msg) => format!("failed to create API key: {msg}"),
        })?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
    } else {
        println!("Created API key (role={}):", response.role);
        println!("{}", response.api_key);
        println!();
        println!("Use it with this CLI (CI jobs):");
        println!(
            "  export {}='{}'",
            crate::auth::API_KEY_ENV,
            response.api_key
        );
        println!("or as an agent credential:");
        println!("  export MOXIDIZE_TOKEN='{}'", response.api_key);
        println!("or place it in the agent's token file (see agent/src/auth.rs — MOXIDIZE_TOKEN takes precedence).");
    }
    Ok(())
}

pub fn run_create_agent_token_command(
    agent_id: String,
    role: ApiKeyRole,
    as_json: bool,
) -> Result<(), String> {
    let session_token = crate::auth::load_session_token().map_err(|e| {
        format!(
            "No session token found. Run 'moxidize-cli login --username <admin-user>' first \
             (an Admin account is required to create agent tokens). (Details: {e})"
        )
    })?;

    let response = crate::transport::create_agent_token(&session_token, &agent_id, role.as_wire_str())
        .map_err(|e| match e {
            crate::transport::ApiKeyError::Forbidden => {
                "Server rejected the request (403). Your session may be expired or you're not \
                 logged in as an Admin. Run 'moxidize-cli login --username <admin-user>' and try again."
                    .to_string()
            }
            crate::transport::ApiKeyError::Other(msg) => format!("failed to create agent token: {msg}"),
        })?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
    } else {
        println!(
            "Created agent token (agent_id={}, role={}):",
            response.agent_id, response.role
        );
        println!("{}", response.agent_token);
        println!();
        println!("On the target machine, either:");
        println!("  export MOXIDIZE_TOKEN='{}'", response.agent_token);
        println!("or write it to the agent's token file (agent/src/auth.rs — MOXIDIZE_TOKEN takes precedence):");
        println!("  Linux:   /var/lib/moxidize-agent/agent.token");
        println!("  Windows: C:\\ProgramData\\Moxidize\\agent.token");
    }
    Ok(())
}

pub fn run_create_enrollment_token_command(
    role: ApiKeyRole,
    max_uses: Option<u32>,
    expires_in_secs: Option<i64>,
    as_json: bool,
) -> Result<(), String> {
    let session_token = crate::auth::load_session_token().map_err(|e| {
        format!(
            "No session token found. Run 'moxidize-cli login --username <admin-user>' first \
             (an Admin account is required to create enrollment tokens). (Details: {e})"
        )
    })?;

    let response = crate::transport::create_enrollment_token(&session_token, role.as_wire_str(), max_uses, expires_in_secs)
        .map_err(|e| match e {
            crate::transport::ApiKeyError::Forbidden => {
                "Server rejected the request (403). Your session may be expired or you're not \
                 logged in as an Admin. Run 'moxidize-cli login --username <admin-user>' and try again."
                    .to_string()
            }
            crate::transport::ApiKeyError::Other(msg) => format!("failed to create enrollment token: {msg}"),
        })?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
    } else {
        println!(
            "Created enrollment token (role={}, max_uses={:?}, expires_at={:?}):",
            response.role, response.max_uses, response.expires_at
        );
        println!("{}", response.enrollment_token);
        println!();
        println!("Paste it into .cargo/config.toml's [env] table as MOXIDIZE_ENROLL_TOKEN,");
        println!("then rebuild the agent for Linux/Windows. Any machine running that binary");
        println!("will self-enroll on first start and receive its own unique agent token.");
    }
    Ok(())
}

pub fn run_cli_command(client: &mut WsClient, command: Commands, as_json: bool) {
    match command {
        Commands::Login { .. } => {
            eprintln!("login is handled directly before websocket connection");
        }
        Commands::CreateApiKey { .. } => {
            eprintln!("create-api-key is handled directly before websocket connection");
        }
        Commands::CreateAgentToken { .. } => {
            eprintln!("create-agent-token is handled directly before websocket connection");
        }
        Commands::CreateEnrollmentToken { .. } => {
            eprintln!("create-enrollment-token is handled directly before websocket connection");
        }
        Commands::Archive
        | Commands::Export { .. }
        | Commands::History { .. }
        | Commands::Compare { .. }
        | Commands::Flaky { .. } => {
            eprintln!("archive commands are handled directly before websocket connection");
        }
        Commands::ListAgents => run_single_action(client, UserAction::EnumerateAgents, as_json),
        Commands::RemoveAgent { id } => {
            if require_non_empty("--id", &id) {
                run_single_action(client, UserAction::RemoveAgent(id), as_json);
            }
        }
        Commands::ListScenarios => {
            run_single_action(client, UserAction::EnumerateScenarios, as_json)
        }
        Commands::ListTestScenarios => {
            run_single_action(client, UserAction::EnumerateTestingScenarios, as_json)
        }
        Commands::ListProfiles => run_single_action(client, UserAction::EnumerateProfiles, as_json),
        Commands::StartScenario {
            id,
            lab,
            profile,
            ignore_fresh,
        } => {
            if require_non_empty("--id", &id) {
                run_single_action(
                    client,
                    UserAction::StartScenario(StartScenario {
                        id,
                        lab,
                        profiles: profile,
                        ignore_fresh,
                    }),
                    as_json,
                );
            }
        }
        Commands::StartScenarioAllLabs { id } => {
            if require_non_empty("--id", &id) {
                run_single_action(client, UserAction::StartScenarioAllLabs(id), as_json);
            }
        }
        Commands::Run {
            id,
            inline,
            lab,
            profile,
            param,
            var,
            remote_server,
            wait,
            ignore_fresh,
            timeout,
            junit,
        } => {
            if !wait && junit.is_some() {
                eprintln!("Error: --junit needs --wait");
                std::process::exit(1);
            }
            let wait_limit = if wait {
                match crate::wait::parse_timeout(&timeout) {
                    Ok(d) => Some(d),
                    Err(e) => {
                        eprintln!("Error: {e}");
                        std::process::exit(1);
                    }
                }
            } else {
                None
            };
            let mut started: Vec<String> = Vec::new();
            if remote_server
                .as_deref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(false)
            {
                eprintln!("Error: --remote-server must not be empty");
                return;
            }
            if id.as_deref().map(|s| s.trim().is_empty()).unwrap_or(false) {
                eprintln!("Error: --id must not be empty");
                return;
            }
            if inline
                .as_deref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(false)
            {
                eprintln!("Error: --inline must not be empty");
                return;
            }
            if id.is_none() && inline.is_none() {
                eprintln!("Error: either --id or --inline is required");
                return;
            }
            let overrides = parse_kv_pairs(param);
            let variable_overrides = parse_kv_pairs(var);
            if lab.len() > 1 {
                // Multiple labs → start each in parallel (one QuickRun per lab)
                for lab_id in lab {
                    let config = QuickRunConfig {
                        scenario_id: id.clone(),
                        inline_scenario: inline.clone(),
                        lab: Some(lab_id),
                        parameter_overrides: overrides.clone(),
                        variable_overrides: variable_overrides.clone(),
                        profiles: profile.clone(),
                        remote_server_url: remote_server.clone(),
                        ignore_fresh,
                    };
                    run_quick(client, config, as_json, wait, &mut started);
                }
            } else {
                let config = QuickRunConfig {
                    scenario_id: id,
                    inline_scenario: inline,
                    lab: lab.into_iter().next(),
                    parameter_overrides: overrides,
                    variable_overrides: variable_overrides,
                    profiles: profile,
                    remote_server_url: remote_server,
                    ignore_fresh,
                };
                run_quick(client, config, as_json, wait, &mut started);
            }
            if let Some(limit) = wait_limit {
                let code = crate::wait::wait_for_runs(&started, limit, junit.as_deref(), as_json);
                std::process::exit(code);
            }
        }
        Commands::Validate { .. } => unreachable!("validate runs offline in main"),
        Commands::StopScenario => run_single_action(client, UserAction::StopScenario, as_json),
        Commands::ListRuns => run_single_action(client, UserAction::ListRuns, as_json),
        Commands::StopRun { id } => {
            if require_non_empty("--id", &id) {
                run_single_action(client, UserAction::StopRun(id), as_json);
            }
        }
        Commands::StopStale { older_than_secs } => {
            run_single_action(client, UserAction::StopStaleRuns(older_than_secs), as_json)
        }
        Commands::Reload => run_single_action(client, UserAction::ReloadScenarios, as_json),
        Commands::CreateScenario { id, base_id } => {
            if require_non_empty("--id", &id) && require_non_empty("--base-id", &base_id) {
                run_single_action(
                    client,
                    UserAction::CreateScenario(CreateScenario { base_id, id }),
                    as_json,
                );
            }
        }
        Commands::AgentLogs {
            agent,
            timeout_secs,
            max_events,
        } => {
            if require_non_empty("--agent", &agent) {
                run_stream_action(
                    client,
                    UserAction::AgentLogs(LogSubscription { agent }),
                    Duration::from_secs(timeout_secs),
                    max_events,
                    as_json,
                );
            }
        }
        Commands::AgentLogsAll {
            timeout_secs,
            max_events,
        } => run_stream_action(
            client,
            UserAction::AgentLogsAll,
            Duration::from_secs(timeout_secs),
            max_events,
            as_json,
        ),
        Commands::StopAgentLogs => run_no_response_action(client, UserAction::StopAgentLogs),
        Commands::AppLogs {
            agent,
            timeout_secs,
            max_events,
        } => {
            if require_non_empty("--agent", &agent) {
                run_stream_action(
                    client,
                    UserAction::AppLogs(LogSubscription { agent }),
                    Duration::from_secs(timeout_secs),
                    max_events,
                    as_json,
                );
            }
        }
        Commands::AppLogsAll {
            timeout_secs,
            max_events,
        } => run_stream_action(
            client,
            UserAction::AppLogsAll,
            Duration::from_secs(timeout_secs),
            max_events,
            as_json,
        ),
        Commands::StopAppLogs => run_no_response_action(client, UserAction::StopAppLogs),
        Commands::BackupDb { name } => {
            if require_non_empty("--name", &name) {
                run_single_action(client, UserAction::BackupDB(name), as_json);
            }
        }
        Commands::Report {
            run,
            format,
            template,
        } => run_report_action(client, run, format, template, as_json),
    }
}

/// Starts a quick run; with `wait`, collects the run id instead of only printing it.
fn run_quick(
    client: &mut WsClient,
    config: QuickRunConfig,
    as_json: bool,
    wait: bool,
    started: &mut Vec<String>,
) {
    if !wait {
        run_single_action(client, UserAction::QuickRun(config), as_json);
        return;
    }
    match exchange_action(client, UserAction::QuickRun(config), as_json) {
        Some(UserActionResponse::QuickRunStarted(Ok(id))) => {
            if !as_json {
                println!("Quick run started (run_id={id})");
            }
            started.push(id);
        }
        Some(other) => {
            print_response(other, as_json);
            std::process::exit(1);
        }
        None => std::process::exit(1),
    }
}

fn utc_time_str() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(dur) => {
            let s = dur.as_secs();
            format!("{:02}:{:02}:{:02}", (s / 3600) % 24, (s / 60) % 60, s % 60)
        }
        Err(_) => "??:??:??".to_string(),
    }
}

fn require_non_empty(field: &str, value: &str) -> bool {
    if value.trim().is_empty() {
        eprintln!("Error: '{}' must not be empty", field);
        false
    } else {
        true
    }
}

fn parse_kv_pairs(pairs: Vec<String>) -> std::collections::BTreeMap<String, String> {
    pairs
        .into_iter()
        .filter_map(|s| {
            let (k, v) = s.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect()
}

fn run_single_action(client: &mut WsClient, action: UserAction, as_json: bool) {
    if let Some(response) = exchange_action(client, action, as_json) {
        print_response(response, as_json);
    }
}

/// Sends `action` and returns the server's answer without printing it; errors are printed.
fn exchange_action(
    client: &mut WsClient,
    action: UserAction,
    as_json: bool,
) -> Option<UserActionResponse> {
    if !send_action(client, &action) {
        eprintln!("failed to send command");
        return None;
    }

    // Spawn a background thread that prints dots to stderr every 2 s so the
    // user knows the command is still running. Skipped in JSON mode to avoid
    // corrupting machine-readable output.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let dots_thread = if !as_json {
        Some(std::thread::spawn(move || {
            use std::io::Write;
            loop {
                match done_rx.recv_timeout(Duration::from_secs(2)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        eprint!(".");
                        let _ = std::io::stderr().flush();
                    }
                    _ => break,
                }
            }
        }))
    } else {
        drop(done_rx);
        None
    };

    let outcome = {
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        loop {
            if started_at.elapsed() >= timeout {
                break Err("command timed out waiting for server response".to_string());
            }
            match process_message(client) {
                Ok(UserActionResponse::None) => continue,
                Ok(response) => break Ok(response),
                Err(e) => break Err(format!("failed to read server response: {e}")),
            }
        }
    };

    drop(done_tx);
    if let Some(t) = dots_thread {
        let _ = t.join();
        eprintln!();
    }

    match outcome {
        Ok(response) => Some(response),
        Err(e) => {
            eprintln!("{e}");
            None
        }
    }
}

fn run_no_response_action(client: &mut WsClient, action: UserAction) {
    if send_action(client, &action) {
        println!("request sent");
    } else {
        eprintln!("failed to send command");
    }
}

fn run_stream_action(
    client: &mut WsClient,
    action: UserAction,
    timeout: Duration,
    max_events: usize,
    as_json: bool,
) {
    if !send_action(client, &action) {
        eprintln!("failed to send stream command");
        return;
    }

    let started_at = Instant::now();
    let mut events = 0usize;
    loop {
        if started_at.elapsed() >= timeout {
            return;
        }
        if max_events > 0 && events >= max_events {
            return;
        }
        match process_message(client) {
            Ok(UserActionResponse::None) => continue,
            Ok(UserActionResponse::Logs(v)) => {
                events += 1;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&UserActionResponse::Logs(v.clone())).unwrap()
                    );
                } else {
                    println!("[{}] [{}] {}", utc_time_str(), v.agent, v.msg);
                }
            }
            Ok(UserActionResponse::AppLogs(v)) => {
                events += 1;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&UserActionResponse::AppLogs(v.clone())).unwrap()
                    );
                } else {
                    println!("[{}] [{}] {}", utc_time_str(), v.file, v.msg);
                }
            }
            Ok(UserActionResponse::AgentCompletion(v)) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&UserActionResponse::AgentCompletion(v)).unwrap()
                    );
                } else {
                    println!("completion {}/{}", v.0, v.1);
                }
            }
            Ok(other) => {
                print_response(other, as_json);
            }
            Err(e) => {
                eprintln!("failed to read stream response: {e}");
                return;
            }
        }
    }
}

fn run_report_action(
    client: &mut WsClient,
    run: Option<String>,
    format: ReportFormat,
    template: Option<String>,
    as_json: bool,
) {
    if !send_action(client, &UserAction::Report(run)) {
        eprintln!("failed to send command");
        return;
    }

    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let dots_thread = if !as_json {
        Some(std::thread::spawn(move || {
            use std::io::Write;
            loop {
                match done_rx.recv_timeout(Duration::from_secs(2)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        eprint!(".");
                        let _ = std::io::stderr().flush();
                    }
                    _ => break,
                }
            }
        }))
    } else {
        drop(done_rx);
        None
    };

    let outcome = {
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        loop {
            if started_at.elapsed() >= timeout {
                break Err("command timed out waiting for server response".to_string());
            }
            match process_message(client) {
                Ok(UserActionResponse::None) => continue,
                Ok(response) => break Ok(response),
                Err(e) => break Err(format!("failed to read server response: {e}")),
            }
        }
    };

    drop(done_tx);
    if let Some(t) = dots_thread {
        let _ = t.join();
        eprintln!();
    }

    match outcome {
        Err(e) => eprintln!("{e}"),
        Ok(UserActionResponse::Report(rprt)) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rprt.data).unwrap());
                return;
            }
            let result = match format {
                ReportFormat::Json => persist_report_json(&rprt.id, &rprt.data),
                ReportFormat::Template => {
                    persist_report_with_template(&rprt.id, &rprt.data, template.as_deref())
                }
                ReportFormat::Markdown => persist_report(&rprt.id, &rprt.report),
            };
            match result {
                Ok(file_name) => println!("Generated report {file_name}"),
                Err(e) => eprintln!("failed to save report: {e}"),
            }
        }
        Ok(other) => print_response(other, as_json),
    }
}

fn print_response(response: UserActionResponse, as_json: bool) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
        return;
    }

    match response {
        UserActionResponse::EnumerateAgents(v) => {
            println!("Agents:");
            for item in v {
                let status = if item.connected {
                    "connected"
                } else {
                    "disconnected"
                };
                println!(
                    "- {} ({}) [{}] last_seen_ms={:?}",
                    item.agent.id, item.agent.hostname, status, item.last_seen_ms
                );
            }
        }
        UserActionResponse::EnumerateScenarios(v) => {
            println!("Scenarios:");
            for item in v {
                println!(
                    "- {} (scenes={}, labs={}): {}",
                    item.name, item.scene_count, item.laboratory_count, item.description
                );
            }
        }
        UserActionResponse::EnumerateProfiles(v) => {
            print!("{}", format_profiles(&v));
        }
        UserActionResponse::ReloadScenarios(outcome) => {
            print!("{}", format_reload_outcome(&outcome));
        }
        UserActionResponse::RemoveAgent(v) => println!("Remove agent {}", result_to_string(v)),
        UserActionResponse::EnumerateTestingScenarios(v) => {
            println!("Testing Scenarios:");
            for item in v {
                let base = item.base.as_deref().unwrap_or("-");
                println!(
                    "- {} (base={base}, status={:?}, scenes={}, labs={}): {}",
                    item.id, item.status, item.scene_count, item.laboratory_count, item.description
                );
            }
        }
        UserActionResponse::BackupDB(v) => println!("Server Backup status {}", result_to_string(v)),
        UserActionResponse::StartScenario(v) => match v {
            Ok(run_id) => println!("Start scenario OK (run_id={run_id})"),
            Err(e) => println!("Start scenario ERR: {e}"),
        },
        UserActionResponse::StartScenarioAllLabs(v) => match v {
            Ok(run_ids) => {
                println!("Start scenario OK ({} runs)", run_ids.len());
                for run_id in run_ids {
                    println!("  run_id={run_id}");
                }
            }
            Err(e) => println!("Start scenario ERR: {e}"),
        },
        UserActionResponse::QuickRunStarted(v) => match v {
            Ok(run_id) => println!("Quick run started (run_id={run_id})"),
            Err(e) => println!("Quick run ERR: {e}"),
        },
        UserActionResponse::StopScenario(v) => println!("Stop scenario {}", result_to_string(v)),
        UserActionResponse::StopRun(v) => println!("Stop run {}", result_to_string(v)),
        UserActionResponse::StopStaleRuns(v) => match v {
            Ok(ids) => println!("Stopped {} stale run(s): {}", ids.len(), ids.join(", ")),
            Err(e) => println!("Stop stale runs ERR: {e}"),
        },
        UserActionResponse::ListRuns(v) => {
            println!("Runs:");
            for item in v {
                println!(
                    "- {} scenario={} state={:?} {}/{} tasks profiles={}",
                    item.run_id,
                    item.scenario,
                    item.state,
                    item.completed_tasks,
                    item.total_tasks,
                    if item.profiles.is_empty() {
                        "-".to_string()
                    } else {
                        item.profiles.join("+")
                    }
                );
            }
        }
        UserActionResponse::CreateScenario(v) => {
            println!("Create scenario {}", result_to_string(v))
        }
        UserActionResponse::ResyncTestingScenario(v) => {
            println!("Resync scenario {}", result_to_string(v))
        }
        UserActionResponse::Report(rprt) => match persist_report(&rprt.id, &rprt.report) {
            Ok(file_name) => println!("Generated report {file_name}"),
            Err(e) => eprintln!("failed to save report: {e}"),
        },
        UserActionResponse::Logs(v) => println!("[{}] {}", v.agent, v.msg),
        UserActionResponse::AppLogs(v) => println!("[{}] {}", v.file, v.msg),
        UserActionResponse::AgentCompletion(v) => println!("completion {}/{}", v.0, v.1),
        UserActionResponse::Error(e) => eprintln!("server error: {e}"),
        UserActionResponse::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_parse_key_value_pairs_and_skip_malformed_entries() {
        let result = parse_kv_pairs(vec!["a=1".into(), "malformed".into(), "b=2".into()]);

        let expected: std::collections::BTreeMap<String, String> = [
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "2".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(result, expected);
    }

    #[test]
    fn should_return_empty_map_for_empty_input() {
        let result = parse_kv_pairs(Vec::new());
        assert!(result.is_empty());
    }

    #[test]
    fn should_reject_blank_value_in_require_non_empty() {
        assert!(!require_non_empty("field", "   "));
    }

    #[test]
    fn should_accept_non_empty_value_in_require_non_empty() {
        assert!(require_non_empty("field", "value"));
    }

    #[test]
    fn history_filters_compares_and_finds_flaky_scenes() {
        let run = |id: &str, status: &str, scene: &str| {
            serde_json::json!({
                "run_id": id, "scenario": "smoke", "status": status,
                "scene_status": {"install": "pass", "restart": scene},
                "scenes_total": 2, "scenes_passed": 1, "duration_ms": 1500
            })
        };
        let entries = vec![
            run("r3", "pass", "pass"),
            run("r2", "fail", "fail"),
            run("r1", "pass", "pass"),
        ];
        assert_eq!(filter_history(&entries, None, Some("fail"), 10).len(), 1);
        assert_eq!(filter_history(&entries, Some("smoke"), None, 2).len(), 2);
        assert!(format_history_table(&entries).contains("r3\tsmoke"));
        let diff = compare_runs(&entries, "r2", "r3").unwrap();
        assert!(diff.contains("restart: fail -> pass"), "{diff}");
        assert!(!diff.contains("install:"));
        assert!(compare_runs(&entries, "r2", "nope").is_err());
        let flaky = flaky_scenes(&entries, None, 20);
        assert_eq!(flaky, vec![("smoke".into(), "restart".into(), 2, 1)]);
        assert!(flaky_scenes(&entries, None, 1).is_empty());
    }

    #[test]
    fn profiles_are_listed_with_their_values_and_history_shows_what_a_run_used() {
        use moxidize_core::api::ProfileSummary;
        assert!(format_profiles(&[]).contains("No profiles"));
        let listed = format_profiles(&[ProfileSummary {
            name: "release-1.3.0".into(),
            description: "Release".into(),
            extends: vec!["release-1.2.0".into()],
            variables: [("version".to_string(), "1.3.0".to_string())].into(),
            parameters: vec!["API_KEY".into()],
        }]);
        assert!(listed.contains("- release-1.3.0: Release"), "{listed}");
        assert!(listed.contains("extends: release-1.2.0"), "{listed}");
        assert!(listed.contains("version = 1.3.0"), "{listed}");
        assert!(listed.contains("parameters: API_KEY"), "{listed}");

        let run = |profiles: serde_json::Value, values: serde_json::Value| {
            serde_json::json!({"run_id": "r", "scenario": "s", "status": "pass",
                "profiles": profiles, "values": values})
        };
        let with = format_history_table(&[run(
            serde_json::json!(["staging", "release-1.3.0"]),
            serde_json::json!({"version": "1.3.0"}),
        )]);
        assert!(
            with.contains("staging+release-1.3.0 (version=1.3.0)"),
            "{with}"
        );
        let without = format_history_table(&[run(serde_json::json!([]), serde_json::json!({}))]);
        assert!(without.contains("\t-\t"), "{without}");
    }

    #[test]
    fn archive_table_lists_runs_and_handles_an_empty_archive() {
        assert_eq!(format_archive_table(&[]), "No archived runs.\n");
        let entries = vec![
            serde_json::json!({"run_id": "run-a-1", "scenario": "smoke", "status": "pass", "agents": ["x", "y"], "exchanges": 120}),
            serde_json::json!({"run_id": "run-b-2"}),
        ];
        let table = format_archive_table(&entries);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines[0], "RUN ID\tSCENARIO\tSTATUS\tAGENTS\tEXCHANGES");
        assert_eq!(lines[1], "run-a-1\tsmoke\tpass\t2\t120");
        assert_eq!(
            lines[2], "run-b-2\t-\t-\t0\t0",
            "missing fields must not break the table"
        );
    }

    #[test]
    fn export_file_name_cannot_contain_path_separators() {
        assert_eq!(
            export_file_name("run-myapp-default-17"),
            "run-myapp-default-17.tar.gz"
        );
        assert_eq!(
            export_file_name("../../etc/passwd"),
            ".._.._etc_passwd.tar.gz"
        );
        assert!(!export_file_name("a/b\\c").contains(['/', '\\']));
    }

    #[test]
    fn run_accepts_a_remote_server_override() {
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "moxidize-cli",
            "run",
            "--id",
            "s",
            "--remote-server",
            "http://10.0.0.5:29080",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Run { remote_server, .. }) => {
                assert_eq!(remote_server.as_deref(), Some("http://10.0.0.5:29080"))
            }
            _ => panic!("expected the run command"),
        }
        let none = Cli::try_parse_from(["moxidize-cli", "run", "--id", "s"]).unwrap();
        assert!(matches!(
            none.command,
            Some(Commands::Run {
                remote_server: None,
                ..
            })
        ));
    }

    #[test]
    fn run_wait_flags_parse() {
        use clap::Parser;
        let cli = Cli::try_parse_from([
            "moxidize-cli",
            "run",
            "--id",
            "s",
            "--wait",
            "--timeout",
            "30m",
            "--junit",
            "j.xml",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Run {
                wait,
                timeout,
                junit,
                ..
            }) => {
                assert!(wait);
                assert_eq!(timeout, "30m");
                assert_eq!(junit.as_deref(), Some(std::path::Path::new("j.xml")));
            }
            _ => panic!("expected run"),
        }
        match Cli::try_parse_from(["moxidize-cli", "run", "--id", "s"])
            .unwrap()
            .command
        {
            Some(Commands::Run { wait, timeout, .. }) => {
                assert!(!wait);
                assert_eq!(timeout, "3600s");
            }
            _ => panic!("expected run"),
        }
    }

    #[test]
    fn export_and_archive_are_commands() {
        use clap::Parser;
        let cli = Cli::try_parse_from(["moxidize-cli", "export", "--run", "r1", "-o", "out.tgz"])
            .unwrap();
        assert!(
            matches!(cli.command, Some(Commands::Export { ref run, ref output }) if run == "r1" && output.as_deref() == Some("out.tgz"))
        );
        assert!(
            Cli::try_parse_from(["moxidize-cli", "export"]).is_err(),
            "--run is required"
        );
        assert!(matches!(
            Cli::try_parse_from(["moxidize-cli", "archive"])
                .unwrap()
                .command,
            Some(Commands::Archive)
        ));
    }

    #[test]
    fn reload_outcome_lists_every_skipped_file() {
        use moxidize_core::api::{ReloadOutcome, ScenarioLoadError};
        let ok = ReloadOutcome {
            loaded: 3,
            errors: vec![],
            kept_previous: false,
            ..Default::default()
        };
        assert_eq!(format_reload_outcome(&ok), "Reloaded 3 scenario(s)\n");

        let partial = ReloadOutcome {
            loaded: 2,
            errors: vec![
                ScenarioLoadError {
                    file: "a/b.yaml".into(),
                    message: "unknown top-level key(s): paramters".into(),
                },
                ScenarioLoadError {
                    file: "c.yaml".into(),
                    message: "duplicate scenario name 'x'".into(),
                },
            ],
            kept_previous: false,
            ..Default::default()
        };
        let text = format_reload_outcome(&partial);
        assert!(
            text.starts_with("Reloaded 2 scenario(s)\n2 file(s) skipped:\n"),
            "{text}"
        );
        assert!(text.contains("  a/b.yaml: unknown top-level key(s): paramters\n"));
        assert!(text.contains("  c.yaml: duplicate scenario name 'x'\n"));

        let kept = ReloadOutcome {
            loaded: 5,
            errors: partial.errors.clone(),
            kept_previous: true,
            ..Default::default()
        };
        assert!(format_reload_outcome(&kept)
            .starts_with("Reload failed: nothing could be loaded, keeping the 5"));
    }
}
