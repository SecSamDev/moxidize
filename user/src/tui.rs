use std::{
    collections::{BTreeMap, BTreeSet, LinkedList},
    io,
    io::stdout,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crossterm::{
    event::{self, Event, KeyCode},
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
    ExecutableCommand,
};
use moxidize_core::{
    api::{
        agent::AgentStatus,
        run::{RunState, RunSummary},
        user_actions::{
            CreateScenario, LogSubscription, QuickRunConfig, StartScenario, UserAction,
            UserActionResponse,
        },
        ProfileSummary,
    },
    scenario::{ScenarioSummary, ScenarioSyncStatus, TestingScenarioSummary},
};
use ratatui::{
    prelude::*,
    widgets::{block::*, *},
};

use crate::{
    output::{persist_report, result_to_string},
    transport::{process_message, send_action, WsClient},
};

/// An entry in the vim-style `/` command line: a snake_case name, its help text,
/// and which tabs it's offered on (empty = global, offered on every tab).
struct PaletteCommand {
    name: &'static str,
    description: &'static str,
    tabs: &'static [AppTab],
}

const PALETTE_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand { name: "refresh", description: "Re-fetches agents & runs immediately", tabs: &[] },
    PaletteCommand { name: "list_agents", description: "Refreshes the Agents tab", tabs: &[AppTab::Agents] },
    PaletteCommand { name: "agent_logs_all", description: "Shows all agent logs", tabs: &[AppTab::Agents, AppTab::Logs] },
    PaletteCommand {
        name: "agent_logs",
        description: "Shows an agent's logs <agent_id> (uses the selected agent on the Agents tab if omitted)",
        tabs: &[AppTab::Agents, AppTab::Logs],
    },
    PaletteCommand { name: "stop_agent_logs", description: "Stops receiving agent logs", tabs: &[AppTab::Agents, AppTab::Logs] },
    PaletteCommand { name: "app_logs_all", description: "Shows app logs of all agents", tabs: &[AppTab::Agents, AppTab::Logs] },
    PaletteCommand {
        name: "app_logs",
        description: "Shows app logs of an agent <agent_id> (uses the selected agent on the Agents tab if omitted)",
        tabs: &[AppTab::Agents, AppTab::Logs],
    },
    PaletteCommand { name: "stop_app_logs", description: "Stops receiving app logs", tabs: &[AppTab::Agents, AppTab::Logs] },
    PaletteCommand {
        name: "create_scenario",
        description: "Creates a new testing scenario <id> <base_id> (base_id defaults to the selected scenario)",
        tabs: &[AppTab::Scenarios],
    },
    PaletteCommand {
        name: "start_scenario",
        description: "Starts a testing scenario <id> (uses the selected scenario if omitted)",
        tabs: &[AppTab::Scenarios],
    },
    PaletteCommand {
        name: "start_scenario_all_labs",
        description: "Starts a scenario <id> across every lab (uses the selected scenario if omitted)",
        tabs: &[AppTab::Scenarios],
    },
    PaletteCommand {
        name: "quick_run",
        description: "quick_run [id] [key=value ...] (id defaults to selection; var:key=value sets a variable)",
        tabs: &[AppTab::Scenarios],
    },
    PaletteCommand { name: "stop_scenario", description: "Stops the active testing scenario", tabs: &[] },
    PaletteCommand {
        name: "stop_run",
        description: "Stops a run <run_id> (uses the selected run on the Runs tab if omitted)",
        tabs: &[AppTab::Runs],
    },
    PaletteCommand {
        name: "stop_stale",
        description: "Stops runs still Running after [secs] seconds (default 3600; only those you may stop)",
        tabs: &[AppTab::Runs],
    },
    PaletteCommand {
        name: "profiles_clear",
        description: "Clears the profiles armed for the next start / quick run",
        tabs: &[AppTab::Profiles],
    },
    PaletteCommand { name: "list_scenarios", description: "List all file scenarios", tabs: &[AppTab::Scenarios] },
    PaletteCommand { name: "list_test_scenarios", description: "List all testing scenarios", tabs: &[AppTab::Scenarios] },
    PaletteCommand { name: "reload_scenarios", description: "Hot-reloads scenario YAML files", tabs: &[AppTab::Scenarios] },
    PaletteCommand {
        name: "resync_scenario",
        description: "Resyncs a testing scenario <id> from its base file scenario (uses the selected testing scenario if omitted)",
        tabs: &[AppTab::Scenarios],
    },
    PaletteCommand {
        name: "remove_agent",
        description: "Removes an agent <agent_id> (uses the selected agent on the Agents tab if omitted)",
        tabs: &[AppTab::Agents],
    },
    PaletteCommand { name: "backup", description: "Saves the server state <name>", tabs: &[] },
    PaletteCommand {
        name: "create_api_key",
        description: "Creates an API key <label> [role] (role defaults to tester; requires an Admin session)",
        tabs: &[AppTab::Admin],
    },
    PaletteCommand {
        name: "create_agent_token",
        description: "Creates an agent enrollment token <agent_id> [role] (requires an Admin session)",
        tabs: &[AppTab::Admin],
    },
    PaletteCommand {
        name: "create_enrollment_token",
        description: "Creates a self-enroll token [role] [max_uses] [expires_in_secs] (requires an Admin session)",
        tabs: &[AppTab::Admin],
    },
    PaletteCommand {
        name: "report",
        description: "Generates a markdown report [run_id] (uses the selected run on the Runs tab if omitted)",
        tabs: &[],
    },
    PaletteCommand { name: "exit", description: "Exits the interface", tabs: &[] },
];

const ASCII_ART: &str = r#"
   _____                  .__     .___.__
  /     \    ____ ___  ___|__|  __| _/|__|________  ____
 /  \ /  \  /  _ \\  \/  /|  | / __ | |  |\___   /_/ __ \
/    Y    \(  <_> )>    < |  |/ /_/ | |  | /    / \  ___/
\____|__  / \____//__/\_ \|__|\____ | |__|/_____ \ \___  >
        \/              \/         \/           \/     \/
"#;

const TAB_TITLES: &[&str] = &[
    "Dashboard",
    "Agents",
    "Runs",
    "Scenarios",
    "Logs",
    "Admin",
    "Profiles",
];
/// Age beyond which `X` on the Runs tab treats a `Running` run as stale.
const STALE_RUN_SECS: u64 = 3600;
/// Rows moved by PageUp/PageDown on the Runs tab.
const RUNS_PAGE: usize = 10;
/// Lines / columns moved per PageUp, PageDown, Left and Right in the report view.
const REPORT_PAGE: usize = 20;
const REPORT_HSTEP: usize = 8;
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq, Default, Clone, Copy)]
enum AppTab {
    #[default]
    Dashboard,
    Agents,
    Runs,
    Scenarios,
    Logs,
    Admin,
    Profiles,
}

/// Which runs the Runs tab lists.
#[derive(PartialEq, Eq, Default, Clone, Copy)]
enum RunFilter {
    #[default]
    All,
    Running,
    Finished,
}

impl RunFilter {
    fn next(self) -> Self {
        match self {
            RunFilter::All => RunFilter::Running,
            RunFilter::Running => RunFilter::Finished,
            RunFilter::Finished => RunFilter::All,
        }
    }

    fn label(self) -> &'static str {
        match self {
            RunFilter::All => "all",
            RunFilter::Running => "running",
            RunFilter::Finished => "finished",
        }
    }

    fn matches(self, state: &RunState) -> bool {
        match self {
            RunFilter::All => true,
            RunFilter::Running => *state == RunState::Running,
            RunFilter::Finished => *state != RunState::Running,
        }
    }
}

impl AppTab {
    fn index(self) -> usize {
        match self {
            AppTab::Dashboard => 0,
            AppTab::Agents => 1,
            AppTab::Runs => 2,
            AppTab::Scenarios => 3,
            AppTab::Logs => 4,
            AppTab::Admin => 5,
            AppTab::Profiles => 6,
        }
    }

    fn from_index(i: usize) -> Self {
        match i {
            0 => AppTab::Dashboard,
            1 => AppTab::Agents,
            2 => AppTab::Runs,
            3 => AppTab::Scenarios,
            4 => AppTab::Logs,
            5 => AppTab::Admin,
            _ => AppTab::Profiles,
        }
    }

    fn next(self) -> Self {
        Self::from_index((self.index() + 1) % TAB_TITLES.len())
    }

    fn prev(self) -> Self {
        Self::from_index((self.index() + TAB_TITLES.len() - 1) % TAB_TITLES.len())
    }
}

#[derive(PartialEq, Eq, Default, Clone, Copy)]
enum LogsFocus {
    #[default]
    AgentLogs,
    AppLogs,
}

#[derive(PartialEq, Eq, Default, Clone, Copy)]
enum ScenarioListFocus {
    #[default]
    File,
    Testing,
}

pub fn run_tui(client: WsClient) -> io::Result<()> {
    enable_raw_mode()?;
    stdout().execute(EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut app = UserApp::new(client);
    let run_result = app.run(&mut terminal);
    disable_raw_mode()?;
    stdout().execute(LeaveAlternateScreen)?;
    run_result
}

struct UserApp {
    tab: AppTab,
    logs_focus: LogsFocus,
    scenarios_focus: ScenarioListFocus,
    agents_i: usize,
    runs_i: usize,
    /// Scroll offset of the Runs table; render takes `&self`, hence the `RefCell`.
    runs_table: std::cell::RefCell<TableState>,
    /// Report of the selected run, shown full screen over the tabs.
    report_view: Option<ReportView>,
    /// Set while the report asked for with Enter on the Runs tab is in flight.
    report_pending: bool,
    profiles_i: usize,
    scenarios_i: usize,
    agent_logs_i: usize,
    app_logs_i: usize,
    exit: bool,
    client: WsClient,
    agents: Vec<AgentStatus>,
    runs: Vec<RunSummary>,
    runs_filter: RunFilter,
    profiles: Vec<ProfileSummary>,
    /// Profiles armed on the Profiles tab; applied to the next start / quick run.
    armed_profiles: BTreeSet<String>,
    /// Set while `X` waits for `y` before stopping the stale runs (age threshold, seconds).
    confirm_stale: Option<u64>,
    scenarios: Vec<ScenarioSummary>,
    testing_scenarios: Vec<TestingScenarioSummary>,
    app_logs: LinkedList<[String; 2]>,
    agent_logs: LinkedList<[String; 2]>,
    output: LinkedList<String>,
    input: bool,
    input_text: String,
    command_state: CommandState,
    current_agent_completion: (u32, u32),
    current_agent: Option<String>,
    current_app: Option<String>,
    show_help: bool,
    palette_open: bool,
    palette_query: String,
    palette_selected: usize,
    last_refresh: Instant,
    /// Result channel for an in-flight background admin job (create_api_key /
    /// create_agent_token / create_enrollment_token) — these are blocking HTTP
    /// calls, so they run on a spawned thread instead of the render/input loop.
    pending_admin_job: Option<std::sync::mpsc::Receiver<String>>,
}

/// A run's report, scrolled line by line (and sideways: report tables are wide).
struct ReportView {
    id: String,
    markdown: String,
    lines: Vec<String>,
    top: usize,
    left: usize,
}

impl ReportView {
    fn new(id: String, markdown: String) -> Self {
        let lines = markdown.lines().map(str::to_string).collect();
        Self {
            id,
            markdown,
            lines,
            top: 0,
            left: 0,
        }
    }

    fn scroll(&mut self, code: KeyCode) {
        let last = self.lines.len().saturating_sub(1);
        match code {
            KeyCode::Up => self.top = self.top.saturating_sub(1),
            KeyCode::Down => self.top = (self.top + 1).min(last),
            KeyCode::PageUp => self.top = self.top.saturating_sub(REPORT_PAGE),
            KeyCode::PageDown => self.top = (self.top + REPORT_PAGE).min(last),
            KeyCode::Home => self.top = 0,
            KeyCode::End => self.top = last,
            KeyCode::Left => self.left = self.left.saturating_sub(REPORT_HSTEP),
            KeyCode::Right => self.left += REPORT_HSTEP,
            _ => {}
        }
    }
}

enum CommandState {
    None,
    CreateScenario(CreateScenarioState),
    StartScenario(SelectScenarioState),
    StartScenarioAllLabs(SelectScenarioState),
    QuickRun(SelectScenarioState),
    AgentLogs(SelectAgentState),
    AppLogs(SelectAgentState),
    RemoveAgent(SelectAgentState),
    StopRun(SelectRunState),
    Backup(BackupName),
}

#[derive(Default)]
struct CreateScenarioState {
    id: Option<String>,
    base_id: Option<String>,
}

#[derive(Default)]
struct SelectScenarioState {
    id: Option<String>,
}

#[derive(Default)]
struct SelectAgentState {
    name: Option<String>,
}

#[derive(Default)]
struct SelectRunState {
    run_id: Option<String>,
}

#[derive(Default)]
struct BackupName {
    name: Option<String>,
}

impl UserApp {
    fn new(client: WsClient) -> Self {
        Self {
            tab: AppTab::Dashboard,
            logs_focus: LogsFocus::AgentLogs,
            scenarios_focus: ScenarioListFocus::File,
            exit: false,
            client,
            agents: Vec::new(),
            runs: Vec::new(),
            scenarios: Vec::new(),
            testing_scenarios: Vec::new(),
            app_logs: LinkedList::new(),
            agent_logs: LinkedList::new(),
            output: LinkedList::new(),
            input: false,
            input_text: String::with_capacity(32),
            command_state: CommandState::None,
            agents_i: 0,
            runs_i: 0,
            runs_table: Default::default(),
            report_view: None,
            report_pending: false,
            profiles_i: 0,
            runs_filter: RunFilter::All,
            profiles: Vec::new(),
            armed_profiles: BTreeSet::new(),
            confirm_stale: None,
            scenarios_i: 0,
            agent_logs_i: 0,
            app_logs_i: 0,
            current_agent_completion: (0, 0),
            current_agent: None,
            current_app: None,
            show_help: false,
            palette_open: false,
            palette_query: String::new(),
            palette_selected: 0,
            last_refresh: Instant::now(),
            pending_admin_job: None,
        }
    }

    fn run<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> io::Result<()> {
        self.initial_load();
        while !self.exit {
            terminal.draw(|frame| self.render_frame(frame))?;
            self.handle_events()?;
        }
        Ok(())
    }

    /// Fetches everything the tabs need up front, rather than waiting on the
    /// 2s auto-refresh (which only covers Agents/Runs) or a manual palette command.
    fn initial_load(&mut self) {
        self.send(&UserAction::EnumerateAgents);
        self.send(&UserAction::ListRuns);
        self.send(&UserAction::EnumerateScenarios);
        self.send(&UserAction::EnumerateTestingScenarios);
        self.send(&UserAction::EnumerateProfiles);
    }

    /// The runs the Runs tab shows: filtered, running first, then by finish time (newest first).
    fn visible_runs(&self) -> Vec<&RunSummary> {
        let mut runs: Vec<&RunSummary> = self
            .runs
            .iter()
            .filter(|r| self.runs_filter.matches(&r.state))
            .collect();
        sort_runs(&mut runs);
        runs
    }

    /// The command name typed so far (everything before the first space) and
    /// any whitespace-separated arguments after it.
    fn parse_query(&self) -> (&str, Vec<String>) {
        let mut parts = self.palette_query.split_whitespace();
        let name = parts.next().unwrap_or("");
        let args = parts.map(str::to_string).collect();
        (name, args)
    }

    fn filtered_palette(&self) -> Vec<usize> {
        let (name_query, _) = self.parse_query();
        let q = name_query.to_lowercase();
        PALETTE_COMMANDS
            .iter()
            .enumerate()
            .filter(|(_, c)| c.tabs.is_empty() || c.tabs.contains(&self.tab))
            .filter(|(_, c)| q.is_empty() || c.name.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect()
    }

    fn render_frame(&self, frame: &mut Frame) {
        let outer_layout = Layout::new(
            Direction::Vertical,
            [
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(6),
                Constraint::Length(1),
            ],
        )
        .split(frame.size());

        self.render_tab_bar(frame, outer_layout[0]);

        match self.tab {
            AppTab::Dashboard => self.render_dashboard(frame, outer_layout[1]),
            AppTab::Agents => self.render_agents(frame, outer_layout[1]),
            AppTab::Runs => self.render_runs(frame, outer_layout[1]),
            AppTab::Scenarios => self.render_scenarios(frame, outer_layout[1]),
            AppTab::Logs => self.render_logs(frame, outer_layout[1]),
            AppTab::Admin => self.render_admin(frame, outer_layout[1]),
            AppTab::Profiles => self.render_profiles(frame, outer_layout[1]),
        }

        self.render_console(frame, outer_layout[2]);
        self.render_status_bar(frame, outer_layout[3]);

        if self.show_help {
            self.render_help(frame);
        }
        if self.palette_open {
            self.render_palette(frame);
        }
        if let Some(view) = &self.report_view {
            self.render_report(frame, view);
        }
    }

    fn render_report(&self, frame: &mut Frame, view: &ReportView) {
        let area = frame.size();
        frame.render_widget(Clear, area);
        let title = format!(
            " Results of {} [{}/{}] \u{2191}\u{2193}/PgUp/PgDn/Home/End scroll  \u{2190}\u{2192} pan  s:save  Esc:close ",
            view.id,
            (view.top + 1).min(view.lines.len()),
            view.lines.len()
        );
        let text = view.lines.join("\n");
        frame.render_widget(
            Paragraph::new(text)
                .scroll((
                    view.top.min(u16::MAX as usize) as u16,
                    view.left.min(u16::MAX as usize) as u16,
                ))
                .block(Block::bordered().title(title).style(border_style())),
            area,
        );
    }

    fn render_tab_bar(&self, frame: &mut Frame, area: Rect) {
        let spans: Vec<Span> = TAB_TITLES
            .iter()
            .enumerate()
            .flat_map(|(i, title)| {
                let text = format!(" {}:{} ", i + 1, title);
                let span = if AppTab::from_index(i) == self.tab {
                    Span::styled(text, Style::new().light_yellow().bold())
                } else {
                    Span::styled(text, Style::new().white())
                };
                [span, Span::raw("|")]
            })
            .collect();
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn render_dashboard(&self, frame: &mut Frame, area: Rect) {
        let connected = self.agents.iter().filter(|a| a.connected).count();
        let total = self.agents.len();
        let running = self
            .runs
            .iter()
            .filter(|r| format!("{:?}", r.state) == "Running")
            .count();
        let completed = self
            .runs
            .iter()
            .filter(|r| format!("{:?}", r.state) == "Completed")
            .count();
        let failed = self
            .runs
            .iter()
            .filter(|r| format!("{:?}", r.state) == "Failed")
            .count();

        let mut lines: Vec<Line> = ASCII_ART.trim().lines().map(Line::from).collect();
        lines.push(Line::from(""));
        lines.push(Line::from(format!(
            "Agents: {}/{} connected",
            connected, total
        )));
        lines.push(Line::from(format!(
            "Runs: {} total  ({} running, {} completed, {} failed)",
            self.runs.len(),
            running,
            completed,
            failed
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(
            "Press '/' for the command line, '?' for help, 1-6 to switch tabs.",
        ));

        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered().title(" Dashboard ").style(border_style())),
            area,
        );
    }

    fn render_agents(&self, frame: &mut Frame, area: Rect) {
        let now = now_ms();
        let rows = self.agents.iter().enumerate().map(|(i, a)| {
            let status = if a.connected {
                Span::styled("Connected", Style::new().green())
            } else {
                Span::styled("Disconnected", Style::new().red())
            };
            let last_seen = format_last_seen(a.connected, a.last_seen_ms, now);
            let os: &str = a.agent.os.clone().into();
            let role: &str = a.agent.role.clone().into();
            let row = Row::new(vec![
                Cell::from(a.agent.id.clone()),
                Cell::from(a.agent.hostname.clone()),
                Cell::from(role.to_string()),
                Cell::from(os.to_string()),
                Cell::from(status),
                Cell::from(last_seen),
            ]);
            if i == self.agents_i {
                row.light_yellow()
            } else {
                row.white()
            }
        });
        let widths = [
            Constraint::Percentage(20),
            Constraint::Percentage(20),
            Constraint::Percentage(15),
            Constraint::Percentage(10),
            Constraint::Percentage(15),
            Constraint::Percentage(20),
        ];
        frame.render_widget(
            Table::new(rows, widths)
                .header(
                    Row::new(vec!["ID", "Hostname", "Role", "OS", "Status", "Last seen"]).bold(),
                )
                .block(Block::bordered().title(" Agents ").style(border_style())),
            area,
        );
    }

    fn render_runs(&self, frame: &mut Frame, area: Rect) {
        let now = now_ms();
        let visible = self.visible_runs();
        let rows = visible.iter().enumerate().map(|(i, r)| {
            let age = if r.started_at > 0 {
                format_age(now - r.started_at)
            } else {
                "-".to_string()
            };
            let ended = match r.completed_at {
                Some(t) if t > 0 => format_age(now - t),
                _ => "-".to_string(),
            };
            let profiles = if r.profiles.is_empty() {
                "-".to_string()
            } else {
                r.profiles.join("+")
            };
            let row = Row::new(vec![
                Cell::from(r.run_id.clone()),
                Cell::from(r.scenario.clone()),
                Cell::from(format!("{:?}", r.state)),
                Cell::from(age),
                Cell::from(ended),
                Cell::from(profiles),
                Cell::from(progress_bar(r.completed_tasks, r.total_tasks)),
            ]);
            if i == self.runs_i {
                row.light_yellow()
            } else {
                row.white()
            }
        });
        let widths = [
            Constraint::Percentage(20),
            Constraint::Percentage(16),
            Constraint::Percentage(9),
            Constraint::Percentage(8),
            Constraint::Percentage(8),
            Constraint::Percentage(15),
            Constraint::Percentage(24),
        ];
        let title = format!(
            " Runs [{}: {}/{}] Enter:results f:filter x:stop X:stop stale >{}m ",
            self.runs_filter.label(),
            visible.len(),
            self.runs.len(),
            STALE_RUN_SECS / 60
        );
        let table = Table::new(rows, widths)
            .header(
                Row::new(vec![
                    "Run ID", "Scenario", "State", "Age", "Ended", "Profiles", "Progress",
                ])
                .bold(),
            )
            .block(Block::bordered().title(title).style(border_style()));
        let mut state = self.runs_table.borrow_mut();
        state.select(if visible.is_empty() {
            None
        } else {
            Some(self.runs_i.min(visible.len() - 1))
        });
        frame.render_stateful_widget(table, area, &mut state);
        // Border (2) and header (1) take three lines of the area.
        if visible.len() > usize::from(area.height.saturating_sub(3)) {
            let mut bar = ScrollbarState::new(visible.len()).position(self.runs_i);
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                area.inner(&Margin {
                    vertical: 1,
                    horizontal: 0,
                }),
                &mut bar,
            );
        }
    }

    fn render_profiles(&self, frame: &mut Frame, area: Rect) {
        let split = Layout::new(
            Direction::Horizontal,
            [Constraint::Percentage(40), Constraint::Percentage(60)],
        )
        .split(area);
        let rows = self.profiles.iter().enumerate().map(|(i, p)| {
            let mark = if self.armed_profiles.contains(&p.name) {
                "[x]"
            } else {
                "[ ]"
            };
            let row = Row::new(vec![
                Cell::from(mark),
                Cell::from(p.name.clone()),
                Cell::from(truncate_text(&p.description, 60)),
            ]);
            if i == self.profiles_i {
                row.light_yellow()
            } else {
                row.white()
            }
        });
        let title = format!(
            " Profiles [armed: {}] space:toggle c:clear ",
            if self.armed_profiles.is_empty() {
                "none".to_string()
            } else {
                self.armed_profiles
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("+")
            }
        );
        frame.render_widget(
            Table::new(
                rows,
                [
                    Constraint::Length(4),
                    Constraint::Percentage(35),
                    Constraint::Percentage(65),
                ],
            )
            .header(Row::new(vec!["", "Name", "Description"]).bold())
            .block(Block::bordered().title(title).style(border_style())),
            split[0],
        );

        let detail = match self.profiles.get(self.profiles_i) {
            None => "No profiles (the server offers none, or they have not loaded yet).".into(),
            Some(p) => {
                let mut out = format!("{}\n{}\n", p.name, p.description);
                if p.extends.is_empty() {
                    out.push_str("\nExtends: -\n");
                } else {
                    out.push_str(&format!("\nExtends: {}\n", p.extends.join(" -> ")));
                }
                out.push_str("\nVariables:\n");
                if p.variables.is_empty() {
                    out.push_str("  -\n");
                }
                for (k, v) in &p.variables {
                    out.push_str(&format!("  {k} = {v}\n"));
                }
                out.push_str("\nParameters (names only):\n");
                if p.parameters.is_empty() {
                    out.push_str("  -\n");
                }
                for name in &p.parameters {
                    out.push_str(&format!("  {name}\n"));
                }
                out
            }
        };
        frame.render_widget(
            Paragraph::new(detail)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title(" Detail ").style(border_style())),
            split[1],
        );
    }

    fn render_scenarios(&self, frame: &mut Frame, area: Rect) {
        let split = Layout::new(
            Direction::Vertical,
            [Constraint::Percentage(50), Constraint::Percentage(50)],
        )
        .split(area);

        let file_focused = self.scenarios_focus == ScenarioListFocus::File;
        let file_rows = self.scenarios.iter().enumerate().map(|(i, s)| {
            let row = Row::new(vec![
                Cell::from(s.name.clone()),
                Cell::from(truncate_text(&s.description, 100)),
                Cell::from(s.scene_count.to_string()),
                Cell::from(s.laboratory_count.to_string()),
            ]);
            if file_focused && i == self.scenarios_i {
                row.light_yellow()
            } else {
                row.white()
            }
        });
        let file_widths = [
            Constraint::Percentage(15),
            Constraint::Percentage(65),
            Constraint::Percentage(10),
            Constraint::Percentage(10),
        ];
        let file_block = Block::bordered()
            .title(" File Scenarios ")
            .style(border_style());
        frame.render_widget(
            Table::new(file_rows, file_widths)
                .header(Row::new(vec!["Name", "Description", "Scenes", "Labs"]).bold())
                .block(if file_focused {
                    file_block.blue()
                } else {
                    file_block
                }),
            split[0],
        );

        let testing_focused = self.scenarios_focus == ScenarioListFocus::Testing;
        let testing_rows = self.testing_scenarios.iter().enumerate().map(|(i, s)| {
            let base = s.base.clone().unwrap_or_else(|| "-".to_string());
            let status = match s.status {
                ScenarioSyncStatus::InSync => Span::styled("In Sync", Style::new().green()),
                ScenarioSyncStatus::Diverged => Span::styled("Diverged", Style::new().yellow()),
                ScenarioSyncStatus::BaseMissing => Span::styled("Base Missing", Style::new().red()),
                ScenarioSyncStatus::NoBase => Span::styled("No Base", Style::new().gray()),
            };
            let row = Row::new(vec![
                Cell::from(s.id.clone()),
                Cell::from(base),
                Cell::from(status),
                Cell::from(truncate_text(&s.description, 100)),
                Cell::from(s.scene_count.to_string()),
                Cell::from(s.laboratory_count.to_string()),
            ]);
            if testing_focused && i == self.scenarios_i {
                row.light_yellow()
            } else {
                row.white()
            }
        });
        let testing_widths = [
            Constraint::Percentage(12),
            Constraint::Percentage(12),
            Constraint::Percentage(10),
            Constraint::Percentage(56),
            Constraint::Percentage(5),
            Constraint::Percentage(5),
        ];
        let testing_block = Block::bordered()
            .title(" Testing Scenarios ")
            .style(border_style());
        frame.render_widget(
            Table::new(testing_rows, testing_widths)
                .header(
                    Row::new(vec!["Id", "Base", "Sync", "Description", "Scenes", "Labs"]).bold(),
                )
                .block(if testing_focused {
                    testing_block.blue()
                } else {
                    testing_block
                }),
            split[1],
        );
    }

    fn render_logs(&self, frame: &mut Frame, area: Rect) {
        let split = Layout::new(
            Direction::Vertical,
            [Constraint::Percentage(50), Constraint::Percentage(50)],
        )
        .split(area);

        let agent_rows = self
            .agent_logs
            .iter()
            .skip(self.agent_logs_i)
            .map(|v| Row::new(vec![v[0].as_str(), v[1].as_str()]).white());
        let agent_scroll = format!(
            "{}/{} | \u{2195} {}/{}",
            self.current_agent_completion.0,
            self.current_agent_completion.1,
            self.agent_logs_i,
            self.agent_logs.len()
        );
        frame.render_widget(
            if self.logs_focus == LogsFocus::AgentLogs {
                Table::new(
                    agent_rows,
                    [Constraint::Max(10), Constraint::Percentage(100)],
                )
                .block(
                    Block::bordered()
                        .style(border_style())
                        .title(format!(
                            " Agent Logs ({}) ",
                            self.current_agent.as_deref().unwrap_or("-")
                        ))
                        .title_bottom(agent_scroll.as_str())
                        .blue(),
                )
            } else {
                Table::new(
                    agent_rows,
                    [Constraint::Max(10), Constraint::Percentage(100)],
                )
                .block(
                    Block::bordered()
                        .style(border_style())
                        .title(format!(
                            " Agent Logs ({}) ",
                            self.current_agent.as_deref().unwrap_or("-")
                        ))
                        .title_bottom(agent_scroll.as_str()),
                )
            },
            split[0],
        );

        let app_rows = self
            .app_logs
            .iter()
            .skip(self.app_logs_i)
            .map(|v| Row::new(vec![v[0].as_str(), v[1].as_str()]).white());
        let app_scroll = format!("\u{2195} {}/{}", self.app_logs_i, self.app_logs.len());
        frame.render_widget(
            if self.logs_focus == LogsFocus::AppLogs {
                Table::new(app_rows, [Constraint::Max(10), Constraint::Percentage(100)]).block(
                    Block::bordered()
                        .style(border_style())
                        .title(format!(
                            " App Logs ({}) ",
                            self.current_app.as_deref().unwrap_or("-")
                        ))
                        .title_bottom(app_scroll.as_str())
                        .blue(),
                )
            } else {
                Table::new(app_rows, [Constraint::Max(10), Constraint::Percentage(100)]).block(
                    Block::bordered()
                        .style(border_style())
                        .title(format!(
                            " App Logs ({}) ",
                            self.current_app.as_deref().unwrap_or("-")
                        ))
                        .title_bottom(app_scroll.as_str()),
                )
            },
            split[1],
        );
    }

    fn render_admin(&self, frame: &mut Frame, area: Rect) {
        let lines = vec![
            Line::from("Admin commands (open the command line with '/'):"),
            Line::from(""),
            Line::from("  create_api_key <label> [role]           Create an API key for CI/scripting"),
            Line::from("  create_agent_token <agent_id> [role]    Create a token for one agent to enroll with"),
            Line::from("  create_enrollment_token [role] [max_uses] [expires_in_secs]"),
            Line::from("                                           Create a self-enroll token for any agent"),
            Line::from("  backup <name>                           Snapshot the server's current state"),
            Line::from(""),
            Line::from("role defaults to 'tester' — one of: tester, admin, builder, vm_spawner, version_detector"),
            Line::from(""),
            Line::from("Requires an Admin session: run 'moxidize-cli login --username <admin-user>' first."),
        ];
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" Admin ").style(border_style())),
            area,
        );
    }

    /// Runs a blocking admin job (an HTTP call gated on the loaded session
    /// token) on a background thread so the render/input loop never stalls,
    /// and stores the result channel for `check_pending_admin_job` to poll.
    fn spawn_admin_job<F>(&mut self, job: F)
    where
        F: FnOnce() -> String + Send + 'static,
    {
        if self.pending_admin_job.is_some() {
            self.show_text(
                "An admin command is already running — wait for it to finish.".to_string(),
            );
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(job());
        });
        self.pending_admin_job = Some(rx);
        self.show_text("Running...".to_string());
    }

    /// Polled every event-loop tick: surfaces the result of an in-flight
    /// `spawn_admin_job` once its background thread finishes.
    fn check_pending_admin_job(&mut self) {
        let Some(rx) = &self.pending_admin_job else {
            return;
        };
        match rx.try_recv() {
            Ok(text) => {
                self.pending_admin_job = None;
                self.show_text(text);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pending_admin_job = None;
                self.show_text("Admin command thread ended unexpectedly.".to_string());
            }
        }
    }

    fn create_api_key(&mut self, label: String, role: crate::cli::ApiKeyRole) {
        self.spawn_admin_job(move || match crate::auth::load_session_token() {
            Ok(token) => match crate::transport::create_api_key(&token, &label, role.as_wire_str()) {
                Ok(resp) => format!("Created API key (role={}): {}", resp.role, resp.api_key),
                Err(e) => format!("create_api_key failed: {}", format_api_key_error(&e)),
            },
            Err(e) => format!(
                "create_api_key: no session token ({e}). Run 'moxidize-cli login --username <admin-user>' first."
            ),
        });
    }

    fn create_agent_token(&mut self, agent_id: String, role: crate::cli::ApiKeyRole) {
        self.spawn_admin_job(move || match crate::auth::load_session_token() {
            Ok(token) => match crate::transport::create_agent_token(&token, &agent_id, role.as_wire_str()) {
                Ok(resp) => format!(
                    "Created agent token (agent_id={}, role={}): {}",
                    resp.agent_id, resp.role, resp.agent_token
                ),
                Err(e) => format!("create_agent_token failed: {}", format_api_key_error(&e)),
            },
            Err(e) => format!(
                "create_agent_token: no session token ({e}). Run 'moxidize-cli login --username <admin-user>' first."
            ),
        });
    }

    fn create_enrollment_token(
        &mut self,
        role: crate::cli::ApiKeyRole,
        max_uses: Option<u32>,
        expires_in_secs: Option<i64>,
    ) {
        self.spawn_admin_job(move || match crate::auth::load_session_token() {
            Ok(token) => match crate::transport::create_enrollment_token(&token, role.as_wire_str(), max_uses, expires_in_secs) {
                Ok(resp) => format!(
                    "Created enrollment token (role={}): {}",
                    resp.role, resp.enrollment_token
                ),
                Err(e) => format!("create_enrollment_token failed: {}", format_api_key_error(&e)),
            },
            Err(e) => format!(
                "create_enrollment_token: no session token ({e}). Run 'moxidize-cli login --username <admin-user>' first."
            ),
        });
    }

    fn render_console(&self, frame: &mut Frame, area: Rect) {
        let output_rows = self.output.iter().map(|v| Row::new(vec![v.as_str()]));
        let output_rows = ConsoleIterator::new(
            output_rows,
            if self.input {
                Some(Row::new(vec![self.input_text.as_str()]).white())
            } else {
                None
            },
        );
        frame.render_widget(
            Table::new(output_rows, [Constraint::Percentage(100)])
                .block(Block::bordered().title(" Console ").style(border_style())),
            area,
        );
    }

    fn render_status_bar(&self, frame: &mut Frame, area: Rect) {
        let status = format!(
            " Agent: {}  |  App: {}  |  Completion: {}/{}  |  '/' commands  |  '?' help ",
            self.current_agent.as_deref().unwrap_or("none"),
            self.current_app.as_deref().unwrap_or("none"),
            self.current_agent_completion.0,
            self.current_agent_completion.1,
        );
        frame.render_widget(
            Paragraph::new(status).style(Style::default().fg(Color::DarkGray)),
            area,
        );
    }

    fn render_help(&self, frame: &mut Frame) {
        let area = centered_rect(58, 60, frame.size());
        frame.render_widget(Clear, area);
        let help_text = "  Key Bindings\n\n\
                          q           Quit\n\
                          ?           Toggle this help\n\
                          /           Open command line\n\
                          1-7         Jump to a tab\n\
                          Tab/S-Tab   Cycle tabs\n\
                          \u{2191} / \u{2193}       Scroll active tab's list / logs\n\
                          \u{2190} / \u{2192}       Switch Agent/App logs focus (Logs tab)\n\
                          Enter       Run selection / confirm input\n\
                          Enter       Runs: results of the selected run\n\
                          f / x / X   Runs: filter / stop selected / stop stale\n\
                          space / c   Profiles: arm for next start / clear\n\
                          Esc         Close palette / cancel input\n\
                          Backspace   Delete character";
        frame.render_widget(
            Paragraph::new(help_text).block(
                Block::bordered()
                    .title(" Help (press any key to close) ")
                    .style(border_style()),
            ),
            area,
        );
    }

    fn render_palette(&self, frame: &mut Frame) {
        let area = centered_rect(60, 70, frame.size());
        frame.render_widget(Clear, area);
        let layout = Layout::new(
            Direction::Vertical,
            [Constraint::Length(3), Constraint::Min(0)],
        )
        .split(area);

        frame.render_widget(
            Paragraph::new(format!("/{}", self.palette_query)).block(
                Block::bordered()
                    .title(" Command Line ")
                    .style(border_style()),
            ),
            layout[0],
        );

        let indices = self.filtered_palette();
        let rows = indices.iter().enumerate().map(|(row_i, &cmd_i)| {
            let c = &PALETTE_COMMANDS[cmd_i];
            let row = Row::new(vec![c.name, c.description]);
            if row_i == self.palette_selected {
                row.light_yellow()
            } else {
                row.white()
            }
        });
        frame.render_widget(
            Table::new(
                rows,
                [Constraint::Percentage(40), Constraint::Percentage(60)],
            )
            .block(Block::bordered().style(border_style())),
            layout[1],
        );
    }

    fn handle_events(&mut self) -> io::Result<()> {
        self.check_executed_command();
        self.check_pending_admin_job();
        self.maybe_auto_refresh();
        if event::poll(std::time::Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == event::KeyEventKind::Press {
                    self.handle_key(key.code);
                }
            }
        }
        self.receive_data();
        Ok(())
    }

    fn maybe_auto_refresh(&mut self) {
        if self.last_refresh.elapsed() >= REFRESH_INTERVAL {
            self.last_refresh = Instant::now();
            self.send(&UserAction::EnumerateAgents);
            self.send(&UserAction::ListRuns);
        }
    }

    fn handle_key(&mut self, code: KeyCode) {
        if self.show_help {
            self.show_help = false;
            return;
        }
        if self.report_view.is_some() {
            self.handle_report_key(code);
            return;
        }
        if self.palette_open {
            self.handle_palette_key(code);
            return;
        }
        if self.input {
            self.handle_input_key(code);
            return;
        }
        if let Some(secs) = self.confirm_stale.take() {
            if code == KeyCode::Char('y') {
                self.send(&UserAction::StopStaleRuns(secs));
            } else {
                self.show_text("[Cancelled]".into());
            }
            return;
        }
        match code {
            KeyCode::Char('f') if self.tab == AppTab::Runs => {
                self.runs_filter = self.runs_filter.next();
                self.runs_i = 0;
            }
            KeyCode::Char('x') if self.tab == AppTab::Runs => match self.contextual_run_id() {
                Some(id) => self.stop_run(id),
                None => self.show_text("No run selected".into()),
            },
            KeyCode::Char('X') if self.tab == AppTab::Runs => self.ask_stop_stale(STALE_RUN_SECS),
            KeyCode::Enter if self.tab == AppTab::Runs => match self.contextual_run_id() {
                Some(id) => {
                    self.report_pending = true;
                    self.show_text(format!("Loading results of {id}..."));
                    self.send(&UserAction::Report(Some(id)));
                }
                None => self.show_text("No run selected".into()),
            },
            KeyCode::Char(' ') | KeyCode::Enter if self.tab == AppTab::Profiles => {
                if let Some(p) = self.profiles.get(self.profiles_i) {
                    let name = p.name.clone();
                    if !self.armed_profiles.remove(&name) {
                        self.armed_profiles.insert(name);
                    }
                }
            }
            KeyCode::Char('c') if self.tab == AppTab::Profiles => self.armed_profiles.clear(),
            KeyCode::Char('q') => self.exit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('/') => self.open_palette(),
            KeyCode::Char('1') => self.tab = AppTab::Dashboard,
            KeyCode::Char('2') => self.tab = AppTab::Agents,
            KeyCode::Char('3') => self.tab = AppTab::Runs,
            KeyCode::Char('4') => self.tab = AppTab::Scenarios,
            KeyCode::Char('5') => self.tab = AppTab::Logs,
            KeyCode::Char('6') => self.tab = AppTab::Admin,
            KeyCode::Char('7') => self.tab = AppTab::Profiles,
            KeyCode::Tab => self.tab = self.tab.next(),
            KeyCode::BackTab => self.tab = self.tab.prev(),
            KeyCode::Up => self.scroll_active(true),
            KeyCode::Down => self.scroll_active(false),
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End
                if self.tab == AppTab::Runs =>
            {
                let last = self.visible_runs().len().saturating_sub(1);
                self.runs_i = match code {
                    KeyCode::PageUp => self.runs_i.saturating_sub(RUNS_PAGE),
                    KeyCode::PageDown => (self.runs_i + RUNS_PAGE).min(last),
                    KeyCode::Home => 0,
                    _ => last,
                };
            }
            KeyCode::Left | KeyCode::Right => {
                if self.tab == AppTab::Logs {
                    self.logs_focus = match self.logs_focus {
                        LogsFocus::AgentLogs => LogsFocus::AppLogs,
                        LogsFocus::AppLogs => LogsFocus::AgentLogs,
                    };
                } else if self.tab == AppTab::Scenarios {
                    self.scenarios_focus = match self.scenarios_focus {
                        ScenarioListFocus::File => ScenarioListFocus::Testing,
                        ScenarioListFocus::Testing => ScenarioListFocus::File,
                    };
                    self.scenarios_i = 0;
                }
            }
            _ => {}
        }
    }

    fn handle_report_key(&mut self, code: KeyCode) {
        let Some(view) = self.report_view.as_mut() else {
            return;
        };
        match code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => self.report_view = None,
            KeyCode::Char('s') => {
                let text = match persist_report(&view.id, &view.markdown) {
                    Ok(file_name) => format!("Generated report {file_name}"),
                    Err(e) => format!("failed to save report: {e}"),
                };
                self.show_text(text);
            }
            other => view.scroll(other),
        }
    }

    fn handle_input_key(&mut self, code: KeyCode) {
        if code == KeyCode::Esc {
            self.input = false;
            self.input_text.clear();
            self.command_state = CommandState::None;
            self.show_text("[Cancelled]".into());
        } else if code == KeyCode::Backspace {
            self.input_text.pop();
        } else if code == KeyCode::Enter {
            self.input = false;
        } else if let KeyCode::Char(c) = code {
            self.input_text.push(c);
        }
    }

    fn handle_palette_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Esc => {
                self.palette_open = false;
                self.palette_query.clear();
                self.palette_selected = 0;
            }
            KeyCode::Backspace => {
                self.palette_query.pop();
                self.palette_selected = 0;
            }
            KeyCode::Up => {
                if self.palette_selected > 0 {
                    self.palette_selected -= 1;
                }
            }
            KeyCode::Down => {
                let len = self.filtered_palette().len();
                if self.palette_selected + 1 < len {
                    self.palette_selected += 1;
                }
            }
            KeyCode::Enter => {
                let (typed_name, args) = self.parse_query();
                let typed_name = typed_name.to_string();
                let resolved = if PALETTE_COMMANDS.iter().any(|c| c.name == typed_name) {
                    Some(typed_name)
                } else {
                    let indices = self.filtered_palette();
                    indices
                        .get(self.palette_selected)
                        .map(|&i| PALETTE_COMMANDS[i].name.to_string())
                };
                self.palette_open = false;
                self.palette_query.clear();
                self.palette_selected = 0;
                if let Some(name) = resolved {
                    self.run_command(&name, args);
                }
            }
            KeyCode::Char(c) => {
                self.palette_query.push(c);
                self.palette_selected = 0;
            }
            _ => {}
        }
    }

    fn open_palette(&mut self) {
        self.palette_open = true;
        self.palette_query.clear();
        self.palette_selected = 0;
    }

    fn scroll_active(&mut self, up: bool) {
        match self.tab {
            AppTab::Agents => scroll_index(&mut self.agents_i, self.agents.len(), up),
            AppTab::Runs => {
                let len = self.visible_runs().len();
                scroll_index(&mut self.runs_i, len, up)
            }
            AppTab::Profiles => scroll_index(&mut self.profiles_i, self.profiles.len(), up),
            AppTab::Scenarios => match self.scenarios_focus {
                ScenarioListFocus::File => {
                    scroll_index(&mut self.scenarios_i, self.scenarios.len(), up)
                }
                ScenarioListFocus::Testing => {
                    scroll_index(&mut self.scenarios_i, self.testing_scenarios.len(), up)
                }
            },
            AppTab::Logs => match self.logs_focus {
                LogsFocus::AgentLogs => {
                    scroll_index(&mut self.agent_logs_i, self.agent_logs.len(), up)
                }
                LogsFocus::AppLogs => scroll_index(&mut self.app_logs_i, self.app_logs.len(), up),
            },
            _ => {}
        }
    }

    fn contextual_agent_id(&self) -> Option<String> {
        if self.tab != AppTab::Agents {
            return None;
        }
        self.agents.get(self.agents_i).map(|a| a.agent.id.clone())
    }

    fn contextual_run_id(&self) -> Option<String> {
        if self.tab != AppTab::Runs {
            return None;
        }
        self.visible_runs()
            .get(self.runs_i)
            .map(|r| r.run_id.clone())
    }

    fn contextual_scenario_id(&self) -> Option<String> {
        if self.tab != AppTab::Scenarios {
            return None;
        }
        match self.scenarios_focus {
            ScenarioListFocus::File => self.scenarios.get(self.scenarios_i).map(|s| s.name.clone()),
            ScenarioListFocus::Testing => self
                .testing_scenarios
                .get(self.scenarios_i)
                .map(|s| s.id.clone()),
        }
    }

    fn get_input_text(&mut self) -> String {
        let mut ret = String::with_capacity(32);
        std::mem::swap(&mut self.input_text, &mut ret);
        ret
    }

    fn check_executed_command(&mut self) {
        if self.input {
            return;
        }
        let txt = self.get_input_text();
        let mut completed = false;
        let mut to_show = Vec::with_capacity(8);
        match &mut self.command_state {
            CommandState::None => return,
            CommandState::CreateScenario(ls) => {
                if ls.id.is_none() {
                    to_show.push(txt.clone());
                    ls.id = Some(txt);
                    if ls.base_id.is_none() {
                        to_show.push("Base scenario ID?".into());
                        self.input = true;
                    }
                } else if ls.base_id.is_none() {
                    to_show.push(txt.clone());
                    ls.base_id = Some(txt);
                }
                if ls.id.is_some() && ls.base_id.is_some() {
                    completed = true
                }
            }
            CommandState::StartScenario(ss) => {
                if ss.id.is_none() {
                    to_show.push(txt.clone());
                    ss.id = Some(txt);
                }
                completed = true;
            }
            CommandState::StartScenarioAllLabs(ss) => {
                if ss.id.is_none() {
                    to_show.push(txt.clone());
                    ss.id = Some(txt);
                }
                completed = true;
            }
            CommandState::QuickRun(ss) => {
                if ss.id.is_none() {
                    to_show.push(txt.clone());
                    ss.id = Some(txt);
                }
                completed = true;
            }
            CommandState::AgentLogs(ss) => {
                if ss.name.is_none() {
                    to_show.push(txt.clone());
                    ss.name = Some(txt);
                }
                completed = true;
            }
            CommandState::AppLogs(ss) => {
                if ss.name.is_none() {
                    to_show.push(txt.clone());
                    ss.name = Some(txt);
                }
                completed = true;
            }
            CommandState::RemoveAgent(ss) => {
                if ss.name.is_none() {
                    to_show.push(txt.clone());
                    ss.name = Some(txt);
                }
                completed = true;
            }
            CommandState::StopRun(ss) => {
                if ss.run_id.is_none() {
                    to_show.push(txt.clone());
                    ss.run_id = Some(txt);
                }
                completed = true;
            }
            CommandState::Backup(b) => {
                if b.name.is_none() {
                    to_show.push(txt.clone());
                    b.name = Some(txt);
                }
                completed = true;
            }
        }
        for txt in to_show {
            self.show_text(txt);
        }
        if completed {
            let mut cs = CommandState::None;
            std::mem::swap(&mut self.command_state, &mut cs);
            self.input_text.clear();
            match cs {
                CommandState::None => {}
                CommandState::CreateScenario(ls) => {
                    self.create_sceanario(ls.id.unwrap(), ls.base_id.unwrap())
                }
                CommandState::StartScenario(ss) => self.start_sceanario(ss.id.unwrap()),
                CommandState::StartScenarioAllLabs(ss) => {
                    self.start_scenario_all_labs(ss.id.unwrap())
                }
                CommandState::QuickRun(ss) => {
                    self.quick_run(ss.id.unwrap(), BTreeMap::new(), BTreeMap::new())
                }
                CommandState::Backup(v) => {
                    self.do_backup(v.name.unwrap());
                }
                CommandState::AppLogs(v) => {
                    self.start_app_logs(v.name.unwrap());
                }
                CommandState::AgentLogs(v) => {
                    self.start_agent_logs(v.name.unwrap());
                }
                CommandState::RemoveAgent(v) => {
                    self.remove_agent(v.name.unwrap());
                }
                CommandState::StopRun(v) => {
                    self.stop_run(v.run_id.unwrap());
                }
            }
        }
    }

    fn run_command(&mut self, name: &str, args: Vec<String>) {
        let first_arg = || args.first().cloned();
        match name {
            "refresh" => {
                self.send(&UserAction::EnumerateAgents);
                self.send(&UserAction::ListRuns);
                self.send(&UserAction::EnumerateProfiles);
            }
            "list_agents" => self.send(&UserAction::EnumerateAgents),
            "agent_logs_all" => self.start_all_agent_logs(),
            "agent_logs" => match first_arg().or_else(|| self.contextual_agent_id()) {
                Some(id) => self.start_agent_logs(id),
                None => self.init_agent_logs(),
            },
            "stop_agent_logs" => self.stop_agent_logs(),
            "app_logs_all" => self.start_all_app_logs(),
            "app_logs" => match first_arg().or_else(|| self.contextual_agent_id()) {
                Some(id) => self.start_app_logs(id),
                None => self.init_app_logs(),
            },
            "stop_app_logs" => self.stop_app_logs(),
            "create_scenario" => {
                let id = args.first().cloned();
                let base_id = args
                    .get(1)
                    .cloned()
                    .or_else(|| self.contextual_scenario_id());
                match (id, base_id) {
                    (Some(id), Some(base_id)) => self.create_sceanario(id, base_id),
                    (Some(id), None) => self.init_creating_scenario_with_id(id),
                    (None, Some(base_id)) => self.init_creating_scenario_with_base(base_id),
                    (None, None) => self.init_creating_scenario(),
                }
            }
            "start_scenario" => match first_arg().or_else(|| self.contextual_scenario_id()) {
                Some(id) => self.start_sceanario(id),
                None => self.init_start_scenario(),
            },
            "start_scenario_all_labs" => {
                match first_arg().or_else(|| self.contextual_scenario_id()) {
                    Some(id) => self.start_scenario_all_labs(id),
                    None => self.init_start_scenario_all_labs(),
                }
            }
            "quick_run" => match first_arg().or_else(|| self.contextual_scenario_id()) {
                Some(id) => {
                    // Any args after the scenario id are `key=value` overrides;
                    // prefix a key with `var:` to set a scenario variable instead of a parameter.
                    let rest = if !args.is_empty() {
                        args.get(1..).unwrap_or(&[])
                    } else {
                        &args[..]
                    };
                    let (parameter_overrides, variable_overrides) = parse_kv_overrides(rest);
                    self.quick_run(id, parameter_overrides, variable_overrides);
                }
                None => self.init_quick_run(),
            },
            "stop_scenario" => self.stop_sceanario(),
            "stop_stale" => {
                let secs = first_arg()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(STALE_RUN_SECS);
                self.send(&UserAction::StopStaleRuns(secs));
            }
            "profiles_clear" => self.armed_profiles.clear(),
            "stop_run" => match first_arg().or_else(|| self.contextual_run_id()) {
                Some(id) => self.stop_run(id),
                None => self.init_stop_run(),
            },
            "list_scenarios" => self.list_scenarios(),
            "list_test_scenarios" => self.list_test_scenarios(),
            "reload_scenarios" => self.send(&UserAction::ReloadScenarios),
            "resync_scenario" => match first_arg().or_else(|| self.contextual_scenario_id()) {
                Some(id) => self.send(&UserAction::ResyncTestingScenario(id)),
                None => self.show_text(
                    "resync_scenario: no testing scenario id given or selected".to_string(),
                ),
            },
            "remove_agent" => match first_arg().or_else(|| self.contextual_agent_id()) {
                Some(id) => self.remove_agent(id),
                None => self.init_remove_agent(),
            },
            "backup" => match first_arg() {
                Some(name) => self.do_backup(name),
                None => self.init_backup(),
            },
            "create_api_key" => match first_arg() {
                Some(label) => {
                    let role = parse_api_key_role(args.get(1));
                    self.create_api_key(label, role);
                }
                None => self
                    .show_text("create_api_key: usage: create_api_key <label> [role]".to_string()),
            },
            "create_agent_token" => match first_arg() {
                Some(agent_id) => {
                    let role = parse_api_key_role(args.get(1));
                    self.create_agent_token(agent_id, role);
                }
                None => self.show_text(
                    "create_agent_token: usage: create_agent_token <agent_id> [role]".to_string(),
                ),
            },
            "create_enrollment_token" => {
                let role = parse_api_key_role(args.first());
                let max_uses = args.get(1).and_then(|v| v.parse::<u32>().ok());
                let expires_in_secs = args.get(2).and_then(|v| v.parse::<i64>().ok());
                self.create_enrollment_token(role, max_uses, expires_in_secs);
            }
            "report" => {
                let run_id = first_arg().or_else(|| self.contextual_run_id());
                self.report_pending = false;
                self.send(&UserAction::Report(run_id));
            }
            "exit" => self.exit = true,
            _ => {}
        }
    }

    fn show_text(&mut self, text: String) {
        self.output.push_front(text);
        if self.output.len() > 1024 {
            for _ in 0..(self.output.len() - 1024) {
                self.output.pop_back();
            }
        }
    }

    fn show_agent_log(&mut self, text: [String; 2]) {
        self.agent_logs.push_front(text);
        if self.agent_logs.len() > 1024 {
            for _ in 0..(self.agent_logs.len() - 1024) {
                self.agent_logs.pop_back();
            }
        }
    }

    fn show_app_log(&mut self, text: [String; 2]) {
        self.app_logs.push_front(text);
        if self.app_logs.len() > 1024 {
            for _ in 0..(self.app_logs.len() - 1024) {
                self.app_logs.pop_back();
            }
        }
    }

    fn receive_data(&mut self) {
        loop {
            let msg = match process_message(&mut self.client) {
                Ok(v) => v,
                Err(_) => break,
            };
            match msg {
                UserActionResponse::Logs(v) => {
                    self.show_agent_log([v.agent, v.msg]);
                    return;
                }
                UserActionResponse::AgentCompletion(v) => {
                    self.current_agent_completion = v;
                }
                UserActionResponse::AppLogs(v) => {
                    self.show_app_log([v.file, v.msg]);
                    return;
                }
                UserActionResponse::EnumerateAgents(v) => {
                    self.agents = v;
                    return;
                }
                UserActionResponse::BackupDB(v) => {
                    self.show_text(format!("Server Backup status {}", result_to_string(v)));
                }
                UserActionResponse::StartScenario(v) => match v {
                    Ok(run_id) => self.show_text(format!("Start scenario OK (run_id={run_id})")),
                    Err(e) => self.show_text(format!("Start scenario ERR: {e}")),
                },
                UserActionResponse::StopScenario(v) => {
                    self.show_text(format!("Stop scenario {}", result_to_string(v)));
                }
                UserActionResponse::StopRun(v) => {
                    self.show_text(format!("Stop run {}", result_to_string(v)));
                }
                UserActionResponse::StopStaleRuns(v) => {
                    match v {
                        Ok(ids) => self.show_text(format!("Stopped {} stale run(s)", ids.len())),
                        Err(e) => self.show_text(format!("Stop stale runs ERR: {e}")),
                    }
                    self.send(&UserAction::ListRuns);
                }
                UserActionResponse::ListRuns(v) => {
                    self.runs = v;
                    return;
                }
                UserActionResponse::CreateScenario(v) => {
                    self.show_text(format!("Create scenario {}", result_to_string(v)));
                }
                UserActionResponse::RemoveAgent(v) => {
                    self.show_text(format!("Remove agent {}", result_to_string(v)));
                }
                UserActionResponse::EnumerateProfiles(v) => {
                    self.armed_profiles
                        .retain(|name| v.iter().any(|p| &p.name == name));
                    self.profiles = v;
                    self.profiles_i = self.profiles_i.min(self.profiles.len().saturating_sub(1));
                    return;
                }
                UserActionResponse::EnumerateScenarios(v) => {
                    self.scenarios = v;
                    return;
                }
                UserActionResponse::Error(e) => self.show_text(format!("Server error: {e}")),
                UserActionResponse::ReloadScenarios(outcome) => {
                    self.show_text(crate::cli::format_reload_outcome(&outcome));
                    self.send(&UserAction::EnumerateScenarios);
                }
                UserActionResponse::EnumerateTestingScenarios(v) => {
                    self.testing_scenarios = v;
                    return;
                }
                UserActionResponse::ResyncTestingScenario(v) => {
                    self.show_text(format!("Resync scenario {}", result_to_string(v)));
                    self.send(&UserAction::EnumerateTestingScenarios);
                }
                UserActionResponse::Report(rprt) if self.report_pending => {
                    self.report_pending = false;
                    self.report_view = Some(ReportView::new(rprt.id, rprt.report));
                    return;
                }
                UserActionResponse::Report(rprt) => {
                    match persist_report(&rprt.id, &rprt.report) {
                        Ok(file_name) => self.show_text(format!("Generated report {}", file_name)),
                        Err(e) => self.show_text(format!("failed to save report: {}", e)),
                    }
                    return;
                }
                UserActionResponse::StartScenarioAllLabs(v) => match v {
                    Ok(run_ids) => {
                        for id in &run_ids {
                            self.show_text(format!("Started lab run: {}", id));
                        }
                    }
                    Err(e) => self.show_text(format!("Start all labs ERR: {e}")),
                },
                UserActionResponse::QuickRunStarted(v) => match v {
                    Ok(run_id) => self.show_text(format!("Quick run started (run_id={run_id})")),
                    Err(e) => self.show_text(format!("Quick run ERR: {e}")),
                },
                UserActionResponse::None => return,
            };
        }
    }

    /// Sends an action and shows an error in the output console on failure.
    fn send(&mut self, action: &UserAction) {
        if !send_action(&mut self.client, action) {
            self.show_text("[ERROR] Failed to send command to server".into());
        }
    }

    fn start_all_agent_logs(&mut self) {
        self.current_agent = Some("*".into());
        self.send(&UserAction::AgentLogsAll);
    }

    fn start_agent_logs(&mut self, agent: String) {
        self.current_agent = Some(agent.clone());
        self.send(&UserAction::AgentLogs(LogSubscription { agent }));
    }

    fn stop_agent_logs(&mut self) {
        self.current_agent = None;
        self.send(&UserAction::StopAgentLogs);
    }

    fn start_all_app_logs(&mut self) {
        self.current_app = Some("*".into());
        self.send(&UserAction::AppLogsAll);
    }

    fn start_app_logs(&mut self, agent: String) {
        self.current_app = Some(agent.clone());
        self.send(&UserAction::AppLogs(LogSubscription { agent }));
    }

    fn stop_app_logs(&mut self) {
        self.current_app = None;
        self.send(&UserAction::StopAppLogs);
    }

    fn list_scenarios(&mut self) {
        self.send(&UserAction::EnumerateScenarios);
    }

    fn list_test_scenarios(&mut self) {
        self.send(&UserAction::EnumerateTestingScenarios);
    }

    fn init_creating_scenario(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::CreateScenario(CreateScenarioState::default());
        self.show_text("Scenario ID?".into());
    }

    fn init_agent_logs(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::AgentLogs(SelectAgentState::default());
        self.show_text("Agent Name?".into());
    }

    fn init_app_logs(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::AppLogs(SelectAgentState::default());
        self.show_text("Agent Name?".into());
    }

    fn init_remove_agent(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::RemoveAgent(SelectAgentState::default());
        self.show_text("Agent ID to remove?".into());
    }

    fn init_stop_run(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::StopRun(SelectRunState::default());
        self.show_text("Run ID to stop?".into());
    }

    fn init_creating_scenario_with_id(&mut self, id: String) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::CreateScenario(CreateScenarioState {
            id: Some(id),
            base_id: None,
        });
        self.show_text("Base scenario ID?".into());
    }

    fn init_creating_scenario_with_base(&mut self, base_id: String) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::CreateScenario(CreateScenarioState {
            id: None,
            base_id: Some(base_id.clone()),
        });
        self.show_text(format!("Base scenario: {base_id}. Scenario ID?"));
    }

    fn create_sceanario(&mut self, id: String, base_id: String) {
        self.send(&UserAction::CreateScenario(CreateScenario { base_id, id }));
    }

    fn init_start_scenario(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::StartScenario(SelectScenarioState::default());
        self.show_text("Scenario ID?".into());
    }

    fn init_start_scenario_all_labs(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::StartScenarioAllLabs(SelectScenarioState::default());
        self.show_text("Scenario ID?".into());
    }

    fn init_quick_run(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::QuickRun(SelectScenarioState::default());
        self.show_text("Scenario ID?".into());
    }

    fn start_sceanario(&mut self, id: String) {
        self.send(&UserAction::StartScenario(StartScenario {
            id,
            lab: None,
            profiles: self.armed_profiles.iter().cloned().collect(),
            ..Default::default()
        }));
    }

    fn start_scenario_all_labs(&mut self, id: String) {
        self.send(&UserAction::StartScenarioAllLabs(id));
    }

    fn quick_run(
        &mut self,
        scenario_id: String,
        parameter_overrides: BTreeMap<String, String>,
        variable_overrides: BTreeMap<String, String>,
    ) {
        self.send(&UserAction::QuickRun(QuickRunConfig {
            scenario_id: Some(scenario_id),
            parameter_overrides,
            variable_overrides,
            profiles: self.armed_profiles.iter().cloned().collect(),
            ..Default::default()
        }));
    }

    fn stop_sceanario(&mut self) {
        self.send(&UserAction::StopScenario);
    }

    fn ask_stop_stale(&mut self, secs: u64) {
        let stale = self
            .runs
            .iter()
            .filter(|r| r.state == RunState::Running && r.started_at > 0)
            .filter(|r| now_ms() - r.started_at >= (secs as i64) * 1_000)
            .count();
        self.show_text(format!(
            "Stop {stale} run(s) Running for over {}m (those you may stop)? Press y to confirm",
            secs / 60
        ));
        self.confirm_stale = Some(secs);
    }

    fn stop_run(&mut self, run_id: String) {
        self.send(&UserAction::StopRun(run_id));
    }

    fn remove_agent(&mut self, agent_id: String) {
        self.send(&UserAction::RemoveAgent(agent_id));
    }

    fn init_backup(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::Backup(BackupName::default());
        self.show_text("Backup name?".into());
    }

    fn do_backup(&mut self, name: String) {
        self.send(&UserAction::BackupDB(name));
    }
}

/// Parses `key=value` tokens (as passed after a scenario id to `quick_run`) into
/// parameter/variable override maps. A `var:` prefix on the key routes it to
/// variable overrides instead of parameter overrides. Tokens without `=` are skipped.
fn parse_kv_overrides(tokens: &[String]) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let mut parameter_overrides = BTreeMap::new();
    let mut variable_overrides = BTreeMap::new();
    for token in tokens {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        if let Some(var_key) = key.strip_prefix("var:") {
            variable_overrides.insert(var_key.to_string(), value.to_string());
        } else {
            parameter_overrides.insert(key.to_string(), value.to_string());
        }
    }
    (parameter_overrides, variable_overrides)
}

/// Parses a role argument (case-insensitive), defaulting to `Tester` when
/// absent or unrecognized.
fn parse_api_key_role(arg: Option<&String>) -> crate::cli::ApiKeyRole {
    arg.and_then(|s| <crate::cli::ApiKeyRole as clap::ValueEnum>::from_str(s, true).ok())
        .unwrap_or_default()
}

fn format_api_key_error(e: &crate::transport::ApiKeyError) -> String {
    match e {
        crate::transport::ApiKeyError::Forbidden => {
            "server rejected the request (403) — session may be expired or not Admin".to_string()
        }
        crate::transport::ApiKeyError::Other(msg) => msg.clone(),
    }
}

/// Running runs first (newest start first), then finished runs by finish time, newest first.
/// A finished run without `completed_at` (older server) falls back to its start time.
fn sort_runs(runs: &mut [&RunSummary]) {
    let key = |r: &RunSummary| match r.state {
        RunState::Running => (1, r.started_at, r.started_at),
        _ => (0, r.completed_at.unwrap_or(r.started_at), r.started_at),
    };
    runs.sort_by(|a, b| key(b).cmp(&key(a)));
}

fn scroll_index(i: &mut usize, len: usize, up: bool) {
    if len == 0 {
        *i = 0;
        return;
    }
    if up {
        *i = if *i > 0 { *i - 1 } else { len - 1 };
    } else {
        *i += 1;
        if *i >= len {
            *i = 0;
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    let first_line = text.lines().next().unwrap_or("");
    if first_line.chars().count() <= max_chars {
        first_line.to_string()
    } else {
        format!(
            "{}…",
            first_line
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    }
}

fn format_last_seen(connected: bool, last_seen_ms: Option<i64>, now: i64) -> String {
    if connected {
        return "-".into();
    }
    match last_seen_ms {
        None => "never".into(),
        Some(ts) => {
            let secs = ((now - ts).max(0)) / 1000;
            if secs < 60 {
                format!("{}s ago", secs)
            } else if secs < 3600 {
                format!("{}m ago", secs / 60)
            } else if secs < 86_400 {
                format!("{}h ago", secs / 3600)
            } else {
                format!("{}d ago", secs / 86_400)
            }
        }
    }
}

fn format_age(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d{}h", secs / 86_400, (secs % 86_400) / 3600)
    }
}

fn progress_bar(completed: usize, total: usize) -> String {
    if total == 0 {
        return "n/a".into();
    }
    let ratio = completed as f64 / total as f64;
    let pct = (ratio * 100.0).round() as u32;
    let filled = (ratio * 10.0).round() as usize;
    let filled = filled.min(10);
    let bar: String = "\u{2588}".repeat(filled) + &"\u{2591}".repeat(10 - filled);
    format!("{} {}% ({}/{})", bar, pct, completed, total)
}

fn border_style() -> Style {
    Style::new().light_cyan()
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::new(
        Direction::Vertical,
        [
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ],
    )
    .split(r);
    Layout::new(
        Direction::Horizontal,
        [
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ],
    )
    .split(popup_layout[1])[1]
}

struct ConsoleIterator<'a, I>
where
    I: Iterator<Item = Row<'a>>,
{
    iter: I,
    element: Option<Row<'a>>,
}

impl<'a, I> Iterator for ConsoleIterator<'a, I>
where
    I: Iterator<Item = Row<'a>>,
{
    type Item = Row<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(v) = self.element.take() {
            return Some(v);
        }
        self.iter.next()
    }
}

impl<'a, I> ConsoleIterator<'a, I>
where
    I: Iterator<Item = Row<'a>>,
{
    fn new(iter: I, element: Option<Row<'a>>) -> Self {
        Self { iter, element }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_advance_from_logs_to_admin_tab() {
        assert_eq!(AppTab::Logs.next(), AppTab::Admin);
    }

    #[test]
    fn should_wrap_from_profiles_back_to_dashboard() {
        assert_eq!(AppTab::Admin.next(), AppTab::Profiles);
        assert_eq!(AppTab::Profiles.next(), AppTab::Dashboard);
    }

    #[test]
    fn run_filter_separates_running_from_finished() {
        assert!(RunFilter::Running.matches(&RunState::Running));
        assert!(!RunFilter::Running.matches(&RunState::Aborted));
        assert!(RunFilter::Finished.matches(&RunState::Failed));
        assert!(!RunFilter::Finished.matches(&RunState::Running));
        assert!(RunFilter::All.matches(&RunState::Completed));
    }

    #[test]
    fn age_is_formatted_compactly() {
        assert_eq!(format_age(45_000), "45s");
        assert_eq!(format_age(5 * 60_000), "5m");
        assert_eq!(format_age(3 * 3_600_000 + 12 * 60_000), "3h12m");
        assert_eq!(format_age(2 * 86_400_000 + 5 * 3_600_000), "2d5h");
    }

    #[test]
    fn should_parse_api_key_role_case_insensitively() {
        let role = parse_api_key_role(Some(&"ADMIN".to_string()));
        assert_eq!(role.as_wire_str(), "admin");
    }

    #[test]
    fn should_default_to_tester_role_when_arg_absent() {
        let role = parse_api_key_role(None);
        assert_eq!(role.as_wire_str(), "tester");
    }

    fn run(id: &str, state: RunState, started: i64, completed: Option<i64>) -> RunSummary {
        RunSummary {
            run_id: id.into(),
            state,
            started_at: started,
            completed_at: completed,
            ..Default::default()
        }
    }

    #[test]
    fn runs_sort_running_first_then_by_finish_time() {
        let runs = vec![
            run("old-finished-late", RunState::Completed, 10, Some(500)),
            run("running", RunState::Running, 20, None),
            run("new-finished-early", RunState::Failed, 400, Some(100)),
            run("legacy", RunState::Aborted, 300, None),
        ];
        let mut refs: Vec<&RunSummary> = runs.iter().collect();
        sort_runs(&mut refs);
        let ids: Vec<&str> = refs.iter().map(|r| r.run_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "running",
                "old-finished-late",
                "legacy",
                "new-finished-early"
            ]
        );
    }

    #[test]
    fn report_view_scrolls_within_its_lines() {
        let mut v = ReportView::new("r".into(), "a\nb\nc".into());
        v.scroll(KeyCode::End);
        assert_eq!(v.top, 2);
        v.scroll(KeyCode::PageDown);
        assert_eq!(v.top, 2);
        v.scroll(KeyCode::Home);
        v.scroll(KeyCode::Up);
        assert_eq!(v.top, 0);
        v.scroll(KeyCode::Right);
        assert_eq!(v.left, REPORT_HSTEP);
    }
}
