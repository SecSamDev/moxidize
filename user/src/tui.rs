use std::{collections::LinkedList, io, io::stdout};

use crossterm::{
    event::{self, Event, KeyCode},
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
    ExecutableCommand,
};
use moxidize_core::api::user_actions::{
    CreateScenario, LogSubscription, StartScenario, UserAction, UserActionResponse,
};
use ratatui::{
    prelude::*,
    widgets::{block::*, *},
};

use crate::{
    output::{persist_report, result_to_string},
    transport::{process_message, send_action, WsClient},
};

const COMMAND_LIST: &[[&str; 2]] = &[
    ["List Agents", "List all agents"],
    ["All Agent logs", "Shows all agent logs"],
    ["Agent logs", "Shows an agent logs"],
    ["Stop agent logs", "Stops receiving agent logs"],
    ["All App logs", "Shows app logs of all agent"],
    ["App logs", "Shows app logs of an agent"],
    ["Stop app logs", "Stops receiving app logs"],
    ["Create scenario", "Creates a new testing scenario"],
    ["Start scenario", "Starts a testing scenario"],
    ["Stop scenario", "Stops a testing scenario"],
    ["List scenarios", "List all file scenario"],
    ["List test scenarios", "List all testing scenarios"],
    ["Backup", "Saves the server state"],
    ["Report", "Generates a markdown report"],
    ["Exit", "Exits the interface"],
];

const ASCII_ART: &str = r#"
   _____                  .__     .___.__
  /     \    ____ ___  ___|__|  __| _/|__|________  ____
 /  \ /  \  /  _ \\  \/  /|  | / __ | |  |\___   /_/ __ \
/    Y    \(  <_> )>    < |  |/ /_/ | |  | /    / \  ___/
\____|__  / \____//__/\_ \|__|\____ | |__|/_____ \ \___  >
        \/              \/         \/           \/     \/
"#;

#[derive(PartialEq, Eq, Default)]
enum SelectedWindow {
    #[default]
    Commands,
    AgentLogs,
    AppLogs,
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
    position: usize,
    agent_logs_i: usize,
    app_logs_i: usize,
    exit: bool,
    client: WsClient,
    app_logs: LinkedList<[String; 2]>,
    agent_logs: LinkedList<[String; 2]>,
    output: LinkedList<String>,
    input: bool,
    input_text: String,
    command_state: CommandState,
    window: SelectedWindow,
    current_agent_completion: (u32, u32),
    current_agent: Option<String>,
    current_app: Option<String>,
    show_help: bool,
}

enum CommandState {
    None,
    CreateScenario(CreateScenarioState),
    StartScenario(SelectScenarioState),
    AgentLogs(SelectAgentState),
    AppLogs(SelectAgentState),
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
struct BackupName {
    name: Option<String>,
}

impl UserApp {
    fn new(client: WsClient) -> Self {
        Self {
            exit: false,
            position: 0,
            client,
            app_logs: LinkedList::new(),
            agent_logs: LinkedList::new(),
            output: LinkedList::new(),
            input: false,
            input_text: String::with_capacity(32),
            command_state: CommandState::None,
            window: SelectedWindow::Commands,
            agent_logs_i: 0,
            app_logs_i: 0,
            current_agent_completion: (0, 0),
            current_agent: None,
            current_app: None,
            show_help: false,
        }
    }

    fn run<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> io::Result<()> {
        while !self.exit {
            terminal.draw(|frame| self.render_frame(frame))?;
            self.handle_events()?;
        }
        Ok(())
    }

    fn render_frame(&self, frame: &mut Frame) {
        // Outer layout: main content area + 1-line status bar at the bottom
        let outer_layout = Layout::new(
            Direction::Vertical,
            [Constraint::Min(0), Constraint::Length(1)],
        )
        .split(frame.size());

        let mut pos = 0;
        let commands = COMMAND_LIST.iter().map(|v| {
            let mut row = Row::new(*v).white();
            if pos == self.position {
                row = row.light_yellow();
            }
            pos += 1;
            row
        });
        let output_rows = self.output.iter().map(|v| Row::new(vec![v.as_str()]));
        let output_rows = ConsoleIterator::new(
            output_rows,
            if self.input {
                Some(Row::new(vec![self.input_text.as_str()]).white())
            } else {
                None
            },
        );
        let app_rows = self
            .app_logs
            .iter()
            .skip(self.app_logs_i)
            .map(|v| Row::new(vec![v[0].as_str(), v[1].as_str()]).white());
        let agent_rows = self
            .agent_logs
            .iter()
            .skip(self.agent_logs_i)
            .map(|v| Row::new(vec![v[0].as_str(), v[1].as_str()]).white());

        let main_layout = Layout::new(
            Direction::Horizontal,
            [Constraint::Percentage(30), Constraint::Percentage(70)],
        )
        .split(outer_layout[0]);

        let left_panel = Layout::new(
            Direction::Vertical,
            [Constraint::Percentage(50), Constraint::Percentage(50)],
        )
        .split(main_layout[0]);

        frame.render_widget(
            if self.window == SelectedWindow::Commands {
                Table::new(commands, [Constraint::Min(20), Constraint::Percentage(100)])
                    .block(Block::bordered().style(border_style()).blue())
            } else {
                Table::new(commands, [Constraint::Min(20), Constraint::Percentage(100)])
                    .block(Block::bordered().style(border_style()))
            },
            left_panel[0],
        );
        frame.render_widget(
            Table::new(output_rows, [Constraint::Percentage(100)])
                .block(Block::bordered().style(border_style())),
            left_panel[1],
        );

        let right_panel = Layout::new(
            Direction::Vertical,
            [Constraint::Min(7), Constraint::Percentage(100)],
        )
        .split(main_layout[1]);

        let right_panel_bottom = Layout::new(
            Direction::Vertical,
            [Constraint::Percentage(50), Constraint::Percentage(50)],
        )
        .split(right_panel[1]);

        frame.render_widget(
            Paragraph::new(ASCII_ART.trim())
                .block(Block::default().set_style(border_style()).borders(Borders::ALL)),
            right_panel[0],
        );

        let agent_scroll = format!(
            "{}/{} | \u{2195} {}/{}",
            self.current_agent_completion.0,
            self.current_agent_completion.1,
            self.agent_logs_i,
            self.agent_logs.len()
        );
        frame.render_widget(
            if self.window == SelectedWindow::AgentLogs {
                Table::new(agent_rows, [Constraint::Max(10), Constraint::Percentage(100)]).block(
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
                Table::new(agent_rows, [Constraint::Max(10), Constraint::Percentage(100)]).block(
                    Block::bordered()
                        .style(border_style())
                        .title(format!(
                            " Agent Logs ({}) ",
                            self.current_agent.as_deref().unwrap_or("-")
                        ))
                        .title_bottom(agent_scroll.as_str()),
                )
            },
            right_panel_bottom[0],
        );

        let app_scroll = format!("\u{2195} {}/{}", self.app_logs_i, self.app_logs.len());
        frame.render_widget(
            if self.window == SelectedWindow::AppLogs {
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
            right_panel_bottom[1],
        );

        // Status bar: shows active subscriptions, completion progress, and help hint
        let status = format!(
            " Agent: {}  |  App: {}  |  Completion: {}/{}  |  ? for help ",
            self.current_agent.as_deref().unwrap_or("none"),
            self.current_app.as_deref().unwrap_or("none"),
            self.current_agent_completion.0,
            self.current_agent_completion.1,
        );
        frame.render_widget(
            Paragraph::new(status).style(Style::default().fg(Color::DarkGray)),
            outer_layout[1],
        );

        // Help overlay — rendered last so it appears on top of everything
        if self.show_help {
            let area = centered_rect(54, 60, frame.size());
            frame.render_widget(Clear, area);
            let help_text = "  Key Bindings\n\n\
                              q           Quit\n\
                              ?           Toggle this help\n\
                              \u{2191} / \u{2193}       Navigate commands / scroll logs\n\
                              \u{2190} / \u{2192}       Switch panels\n\
                              Enter       Execute command / confirm input\n\
                              Esc         Cancel current input\n\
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
    }

    fn handle_events_commands(&mut self) -> io::Result<()> {
        self.check_executed_command();
        if event::poll(std::time::Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == event::KeyEventKind::Press {
                    // Any keypress dismisses the help overlay
                    if self.show_help {
                        self.show_help = false;
                        return Ok(());
                    }
                    if self.input {
                        if key.code == KeyCode::Esc {
                            self.input = false;
                            self.input_text.clear();
                            self.command_state = CommandState::None;
                            self.show_text("[Cancelled]".into());
                        } else if key.code == KeyCode::Backspace {
                            self.input_text.pop();
                        } else if key.code == KeyCode::Enter {
                            self.input = false;
                        } else if let KeyCode::Char(c) = key.code {
                            self.input_text.push(c);
                        }
                    } else if key.code == KeyCode::Char('q') {
                        self.exit = true;
                        return Ok(());
                    } else if key.code == KeyCode::Char('?') {
                        self.show_help = true;
                    } else if key.code == KeyCode::Up {
                        if self.position > 0 {
                            self.position -= 1;
                        } else {
                            self.position = COMMAND_LIST.len() - 1;
                        }
                    } else if key.code == KeyCode::Down {
                        self.position += 1;
                        if self.position >= COMMAND_LIST.len() {
                            self.position = 0;
                        }
                    } else if key.code == KeyCode::Left {
                        self.left_window();
                    } else if key.code == KeyCode::Right {
                        self.right_window();
                    } else if key.code == KeyCode::Enter {
                        self.execute_command();
                    }
                }
            }
        }
        Ok(())
    }

    fn left_window(&mut self) {
        let nw = match self.window {
            SelectedWindow::Commands => SelectedWindow::AppLogs,
            SelectedWindow::AgentLogs => SelectedWindow::Commands,
            SelectedWindow::AppLogs => SelectedWindow::AgentLogs,
        };
        self.window = nw;
    }

    fn right_window(&mut self) {
        let nw = match self.window {
            SelectedWindow::Commands => SelectedWindow::AgentLogs,
            SelectedWindow::AgentLogs => SelectedWindow::AppLogs,
            SelectedWindow::AppLogs => SelectedWindow::Commands,
        };
        self.window = nw;
    }

    fn handle_events_agent_logs(&mut self) -> io::Result<()> {
        if event::poll(std::time::Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == event::KeyEventKind::Press {
                    if key.code == KeyCode::Up {
                        if self.agent_logs_i > 0 {
                            self.agent_logs_i -= 1;
                        } else {
                            self.agent_logs_i = self.agent_logs.len().saturating_sub(1);
                        }
                    } else if key.code == KeyCode::Down {
                        self.agent_logs_i = self.agent_logs_i.saturating_add(1);
                        if self.agent_logs_i >= self.agent_logs.len() {
                            self.agent_logs_i = 0;
                        }
                    } else if key.code == KeyCode::Left {
                        self.left_window();
                    } else if key.code == KeyCode::Right {
                        self.right_window();
                    }
                }
            }
        }
        Ok(())
    }

    fn handle_events_app_logs(&mut self) -> io::Result<()> {
        if event::poll(std::time::Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == event::KeyEventKind::Press {
                    if key.code == KeyCode::Up {
                        if self.app_logs_i > 0 {
                            self.app_logs_i -= 1;
                        } else {
                            self.app_logs_i = self.app_logs.len().saturating_sub(1);
                        }
                    } else if key.code == KeyCode::Down {
                        self.app_logs_i += 1;
                        if self.app_logs_i >= self.app_logs.len() {
                            self.app_logs_i = 0;
                        }
                    } else if key.code == KeyCode::Left {
                        self.left_window();
                    } else if key.code == KeyCode::Right {
                        self.right_window();
                    }
                }
            }
        }
        Ok(())
    }

    fn handle_events(&mut self) -> io::Result<()> {
        match self.window {
            SelectedWindow::Commands => self.handle_events_commands()?,
            SelectedWindow::AgentLogs => self.handle_events_agent_logs()?,
            SelectedWindow::AppLogs => self.handle_events_app_logs()?,
        };
        self.receive_data();
        Ok(())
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
                    to_show.push("Base scenario ID?".into());
                    self.input = true;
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
                CommandState::Backup(v) => {
                    self.do_backup(v.name.unwrap());
                }
                CommandState::AppLogs(v) => {
                    self.start_app_logs(v.name.unwrap());
                }
                CommandState::AgentLogs(v) => {
                    self.start_agent_logs(v.name.unwrap());
                }
            }
        }
    }

    fn execute_command(&mut self) {
        let cmd = match COMMAND_LIST.get(self.position) {
            Some(v) => v[0],
            None => return,
        };
        match cmd {
            "List Agents" => self.list_agents(),
            "All Agent logs" => self.start_all_agent_logs(),
            "Agent logs" => self.init_agent_logs(),
            "Stop agent logs" => self.stop_agent_logs(),
            "All App logs" => self.start_all_app_logs(),
            "App logs" => self.init_app_logs(),
            "Stop app logs" => self.stop_app_logs(),
            "Create scenario" => self.init_creating_scenario(),
            "Start scenario" => self.init_start_scenario(),
            "Stop scenario" => self.stop_sceanario(),
            "List scenarios" => self.list_scenarios(),
            "List test scenarios" => self.list_test_scenarios(),
            "Backup" => self.init_backup(),
            "Report" => self.report(),
            "Exit" => self.exit = true,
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
                    for s in v {
                        self.show_text(format!("- {}", s));
                    }
                    self.show_text("Agents:".into());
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
                UserActionResponse::ListRuns(v) => {
                    for run_id in v {
                        self.show_text(format!("- {}", run_id));
                    }
                    self.show_text("Runs:".into());
                    return;
                }
                UserActionResponse::CreateScenario(v) => {
                    self.show_text(format!("Create scenario {}", result_to_string(v)));
                }
                UserActionResponse::RemoveAgent(v) => {
                    self.show_text(format!("Remove agent {}", result_to_string(v)));
                }
                UserActionResponse::EnumerateScenarios(v) => {
                    for s in v {
                        self.show_text(format!("- {}", s));
                    }
                    self.show_text("Scenarios:".into());
                    return;
                }
                UserActionResponse::EnumerateTestingScenarios(v) => {
                    for s in v {
                        self.show_text(format!("- {}", s));
                    }
                    self.show_text("Testing Scenarios:".into());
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

    fn list_agents(&mut self) {
        self.send(&UserAction::EnumerateAgents);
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

    fn create_sceanario(&mut self, id: String, base_id: String) {
        self.send(&UserAction::CreateScenario(CreateScenario { base_id, id }));
    }

    fn init_start_scenario(&mut self) {
        self.input = true;
        self.input_text.clear();
        self.command_state = CommandState::StartScenario(SelectScenarioState::default());
        self.show_text("Scenario ID?".into());
    }

    fn start_sceanario(&mut self, id: String) {
        self.send(&UserAction::StartScenario(StartScenario { id, lab: None }));
    }

    fn stop_sceanario(&mut self) {
        self.send(&UserAction::StopScenario);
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

    fn report(&mut self) {
        self.send(&UserAction::Report(None));
    }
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
