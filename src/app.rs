use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use anyhow::anyhow;
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::execute;
use crossterm::queue;
use crossterm::style::ResetColor;
use crossterm::terminal::{
    DisableLineWrap, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen,
};
use diesel::SqliteConnection;
use dedent::dedent;
use fnv::FnvHashSet;
use futures::{FutureExt, StreamExt, pin_mut};
use serde_json::json;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;

use crate::agent::Agent;
use crate::command::Command;
use crate::command_history::{CommandHistory, CommandHistoryItem};
use crate::config::{Config, Dirs};
use crate::cwd::Cwd;
use crate::error::AnyResult;
use crate::item::Item;
use crate::item::ItemContent;
use crate::mcp::RegisterMcpServers;
use crate::model::Model;
use crate::model::RevalidateModelsTask;
use crate::provider::Provider;
use crate::query::{DataQuery, QueryError, QueryField};
use crate::request::DefaultClient;
use crate::item::DbItem;
use crate::session::{Session, append_prompt, create_session};
use crate::settings::{ModelRef, Settings};
use crate::skills::{SkillRegistry, SkillsContext};
use crate::task::{Task, TaskContext, TaskError, TaskHandle, Tid};
use crate::terminal::{DefaultTerminal, Terminal};
use crate::tools::{ToolCreateArgs, ToolRegistry};
use crate::ui::Component;
use crate::ui::canvas::Canvas;
use crate::ui::chat::{Chat, Update};
use crate::ui::UiContext;
use crate::ui::style::{THEME_DARK, Theme};
use crate::ui::styled_string::StyledString;
use crate::util::poll;

const EVENT_PUMP_TIMEOUT: Duration = Duration::from_millis(5);

const WELCOME: &str = dedent!(
    "
    Welcome to NagaiCode!

    Type /help for a list of commands."
);

const REWIND_MESSAGE: &str = "Reverted last prompt. To restore, type '/session restore'";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AppEvent {
    SubmitPrompt(String),
    /// A parsed command to execute directly.
    SubmitCommand(Command),
    /// Prompt shown in the history for a running host command.
    CommandPrompt(String),
    /// Output of a host command, rendered after its prompt.
    CommandOutput(String),
    /// Fired when an unvalidated item is committed to the DB.
    DbItemCreated {
        item: DbItem,
    },
    /// Fired when an unvalidated item is committed to the DB.
    DbItemUpdated {
        item: DbItem,
    },
    /// Fired when a validated item is committed to the DB.
    ItemCreated {
        item: Item,
    },
    /// Fired when a validated item is committed to the DB.
    ItemUpdated {
        item: Item,
    },
    /// Navigate to the previous entry in the command history.
    HistoryPrev,
    /// Navigate to the next entry in the command history.
    HistoryNext,
    /// Cancel the active task.
    Interrupt,
    /// The active task was canceled.
    Interrupted,
    /// Report a status message from a background task.
    SystemMessage(String),
    /// Report an error from a background task.
    ErrorMessage(String),
    /// A task has started running.
    TaskStarted(Tid),
    /// A task has ended.
    TaskEnded(Tid),
}

#[derive(Debug)]
enum Poll {
    Input(crossterm::event::Event),
    Event(AppEvent),
}

#[derive(Debug)]
pub(crate) struct Environment {
    pub(crate) terminal: DefaultTerminal,
    pub(crate) client: DefaultClient,
    pub(crate) dirs: Dirs,
    pub(crate) cwd: Cwd,
    pub(crate) mock_transport: Option<crate::mcp::mock::MockTransport>,
}

impl Environment {
    pub(crate) fn new() -> AnyResult<Self> {
        Ok(Self {
            terminal: DefaultTerminal::default(),
            client: DefaultClient::default(),
            dirs: Dirs::new()?,
            cwd: crate::cwd::cwd(),
            mock_transport: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn write_config(&mut self, config: &Config) -> AnyResult<()> {
        let content = toml::to_string(config)?;
        std::fs::write(
            self.dirs.config().join(crate::config::CONFIG_FILE_NAME),
            content,
        )?;
        Ok(())
    }
}

pub struct App {
    config: Arc<Config>,
    terminal: DefaultTerminal,
    terminal_captured: bool,
    chat: Chat,
    selected_model: Option<(Provider, Model)>,
    quit: bool,
    // XXX replace most uses of &'static Theme with Arc<Theme> or Rc<Theme>
    theme: &'static Theme,
    client: DefaultClient,
    dirs: Arc<Dirs>,
    conn: SqliteConnection,
    db_url: String,
    settings: Settings,
    session: Option<Session>,
    rewind_item_id: Option<i32>,
    tool_registry: Arc<ToolRegistry>,
    skill_registry: Arc<SkillRegistry>,
    // Channel for async events
    send: UnboundedSender<AppEvent>,
    recv: UnboundedReceiver<AppEvent>,
    tid_counter: Arc<AtomicU64>,
    // Tracks all tasks including background and child tasks. Sole purpose is
    // stats for the status bar.
    tasks: FnvHashSet<Tid>,
    // Bookkeeping to ensure one foreground task at a time and to allow
    // manual interrupt.
    current_task: Option<TaskHandle<()>>,
    cwd: Arc<Cwd>,
    command_history: CommandHistory,
    mock_transport: Option<crate::mcp::mock::MockTransport>,
}

impl App {
    /// Creates a new `App` instance.
    pub fn new() -> AnyResult<Self> {
        Self::with_environment(Environment::new()?)
    }

    pub(crate) fn with_environment(env: Environment) -> AnyResult<Self> {
        let Environment {
            terminal,
            client,
            dirs,
            cwd,
            mock_transport,
        } = env;
        crate::logging::init_logging(&dirs);
        let config = Arc::new(Config::load(&dirs)?);
        let (w, h) = terminal.size()?;
        let theme = &THEME_DARK;
        let (send, recv) = unbounded_channel();
        let db_url = crate::db::db_url(&dirs)?;
        let mut conn = crate::db::open(&db_url)?;
        let cwd = Arc::new(cwd);
        let tool_registry = Arc::new(ToolRegistry::new(&ToolCreateArgs));
        let skill_registry = Arc::new(SkillRegistry::load(&SkillsContext {
            cwd: &cwd,
            dirs: &dirs,
        }));
        let ui = UiContext::new(Arc::clone(&tool_registry), Arc::clone(&cwd));
        let mut chat = Chat::new(&ui, w, h, theme);
        chat.handle_update(Update::SystemMessage(WELCOME));
        let settings = Settings::open(&db_url)?;
        let selected_model = settings
            .current_model()
            .and_then(|r| r.resolve(&mut conn).ok())
            .flatten();
        let command_history = CommandHistory::load(&mut conn)?;
        Ok(Self {
            config,
            terminal,
            terminal_captured: false,
            chat,
            selected_model,
            quit: false,
            theme,
            client,
            dirs: Arc::new(dirs),
            conn,
            db_url,
            settings,
            session: None,
            rewind_item_id: None,
            tool_registry,
            skill_registry,
            send,
            recv,
            tid_counter: Arc::new(AtomicU64::new(0)),
            tasks: FnvHashSet::default(),
            current_task: None,
            cwd,
            command_history,
            mock_transport,
        })
    }

    /// Returns the currently selected provider and model, if any.
    pub fn selected_model(&self) -> Option<&(Provider, Model)> {
        self.selected_model.as_ref()
    }

    /// Returns the active session, if any.
    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// Returns the database URL.
    pub fn db_url(&self) -> &str {
        &self.db_url
    }

    /// Returns the current working directory.
    pub fn cwd(&self) -> &Arc<Cwd> {
        &self.cwd
    }

    /// Returns args for constructing tools.
    pub fn tool_create_args(&self) -> ToolCreateArgs {
        ToolCreateArgs
    }

    #[cfg(test)]
    pub(crate) async fn call_tool(
        &self,
        tool_name: &str,
        input: &serde_json::Value,
    ) -> crate::item::ToolOutput {
        use crate::agent::AgentContext;
        use crate::tools::ToolCallInfo;

        let context = self.context();
        let agent = if let Some((provider, model)) = self.selected_model.as_ref()
            && let Some(session) = self.session.as_ref()
        {
            Some(AgentContext::new(
                session.clone(),
                provider.clone(),
                model.clone(),
            ))
        } else { None };
        self.tool_registry
            .call(ToolCallInfo::new(tool_name, input, &context, agent.as_ref()))
            .await
            .output
    }

    fn input_text(&self) -> String {
        self.query("/chat/stacked/inner/input/input/inner/text")
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Switches the selected model and persists the choice across runs.
    pub fn switch_model(&mut self, provider: Provider, model: Model) -> AnyResult<()> {
        self.settings.set_current_model(Some(ModelRef {
            provider: provider.name.clone(),
            model: model.id.clone(),
        }))?;
        self.selected_model = Some((provider, model));
        Ok(())
    }

    /// Clears the selected model if it belonged to a deleted provider.
    pub fn on_provider_deleted(&mut self, provider_name: &str) -> AnyResult<()> {
        let deleted_selected = match &self.selected_model {
            Some((provider, _)) => provider.name == provider_name,
            None => false,
        };
        if !deleted_selected {
            return Ok(());
        }
        self.settings.set_current_model(None)?;
        self.selected_model = None;
        Ok(())
    }

    /// Returns a reference to the terminal.
    pub fn terminal(&self) -> &DefaultTerminal {
        &self.terminal
    }

    /// Returns a mutable reference to the terminal.
    pub fn terminal_mut(&mut self) -> &mut DefaultTerminal {
        &mut self.terminal
    }

    /// Returns a mutable reference to the database connection.
    pub(crate) fn conn(&mut self) -> &mut SqliteConnection {
        &mut self.conn
    }

    /// Returns the tool registry.
    pub fn tool_registry(&self) -> &Arc<ToolRegistry> {
        &self.tool_registry
    }

    /// Returns a mutable reference to the HTTP client.
    pub fn client_mut(&mut self) -> &mut DefaultClient {
        &mut self.client
    }

    /// Creates a blank canvas matching the chat dimensions and theme.
    pub fn make_canvas(&self) -> Vec<StyledString> {
        let style = self.theme.base_style();
        (0..self.chat.height())
            .map(|_| StyledString::new(style, 2 * self.chat.width()))
            .collect()
    }

    /// Draws the chat component onto the given canvas.
    pub fn draw(&self, canvas: Canvas) {
        self.chat.draw(canvas);
    }

    /// Renders the current state to the terminal.
    pub fn render(&mut self) -> AnyResult<()> {
        let mut rows = self.make_canvas();
        self.draw(&mut rows);

        for row in &rows {
            debug_assert!(row.width() <= self.chat.width());
        }

        let stdout = self.terminal.stdout();

        queue!(stdout, Hide)?;
        for (y, row) in rows.into_iter().enumerate() {
            queue!(stdout, MoveTo(0, y as u16), row)?;
        }
        if let Some((row, col)) = self.chat.cursor() {
            queue!(stdout, ResetColor, MoveTo(col as u16, row as u16), Show)?;
        }
        stdout.flush()?;
        Ok(())
    }

    /// Handles a terminal input event.
    pub async fn handle_input(&mut self, input: crossterm::event::Event) {
        fn is_keyup(event: &crossterm::event::Event) -> bool {
            use crossterm::event::{Event, KeyEvent, KeyEventKind};
            matches!(event, Event::Key(KeyEvent { kind: KeyEventKind::Release, .. }))
        }

        if is_keyup(&input) { return; }
        let event = self.chat.handle_input(input);
        if let Some(event) = event {
            self.process_event(event).await;
        }
    }

    /// Handles a polled terminal input or app event.
    async fn handle_poll(&mut self, poll: Poll) {
        match poll {
            Poll::Input(event) => self.handle_input(event).await,
            Poll::Event(event) => self.process_event(event).await,
        }
    }

    /// Waits for the next terminal input or app event.
    async fn wait_for_event(&mut self) -> AnyResult<Poll> {
        tokio::select! {
            input = self.terminal.events().next() => Ok(Poll::Input(input.unwrap()?)),
            event = self.recv.recv() => Ok(Poll::Event(event.unwrap())),
        }
    }

    /// Returns a terminal input or app event if one is immediately available.
    async fn poll_event(&mut self) -> AnyResult<Option<Poll>> {
        let events = self.terminal.events();
        pin_mut!(events);
        if let std::task::Poll::Ready(Some(input)) = poll(events).await? {
            return Ok(Some(Poll::Input(input)));
        }
        match self.recv.try_recv() {
            Ok(event) => Ok(Some(Poll::Event(event))),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(anyhow!("app event channel closed")),
        }
    }

    /// Returns whether the app has received a quit signal.
    pub fn quit(&self) -> bool {
        self.quit
    }

    /// Spawns a background task to revalidate stale model lists.
    pub fn spawn_revalidate_models(&mut self) {
        self.spawn_background(RevalidateModelsTask::new(self.client.clone()));
    }

    /// Spawns a background task to register tools from configured MCP servers.
    pub fn spawn_register_mcp_servers(&mut self) -> TaskHandle<()> {
        self.spawn_background(RegisterMcpServers::new())
    }

    async fn run_event_loop(&mut self) -> AnyResult<()> {
        'top: while !self.quit {
            self.render()?;

            let poll = self.wait_for_event().await?;
            self.handle_poll(poll).await;

            'outer: loop {
                let deadline = Instant::now() + EVENT_PUMP_TIMEOUT;
                loop {
                    if self.quit { break 'top; }
                    let Some(poll) = self.poll_event().await? else { break 'outer };
                    self.handle_poll(poll).await;
                    if Instant::now() >= deadline { break; }
                }
                self.render()?;
            }
        }
        Ok(())
    }

    fn capture_terminal(&mut self) -> AnyResult<()> {
        if !self.terminal_captured {
            self.terminal.enable_raw_mode()?;
            execute!(
                self.terminal.stdout(),
                EnterAlternateScreen,
                DisableLineWrap
            )?;
            self.terminal_captured = true;
        }
        Ok(())
    }

    fn release_terminal(&mut self) -> AnyResult<()> {
        if self.terminal_captured {
            execute!(self.terminal.stdout(), EnableLineWrap, LeaveAlternateScreen)?;
            self.terminal.disable_raw_mode()?;
            self.terminal_captured = false;
        }
        Ok(())
    }

    /// Runs the main event loop.
    pub async fn run(&mut self) -> AnyResult<()> {
        self.spawn_revalidate_models();
        self.spawn_register_mcp_servers();
        self.capture_terminal()?;
        self.run_event_loop().await?;
        self.release_terminal()?;
        Ok(())
    }

    async fn process_slash_command(
        &mut self,
        command: &str,
    ) -> AnyResult<String> {
        let command = match crate::command::parse_command(command) {
            Ok(x) => x,
            Err(e) => return Ok(e.to_string()),
        };
        self.run_command(command).await
    }

    /// Executes a parsed command and returns its output.
    async fn run_command(&mut self, command: Command) -> AnyResult<String> {
        match command {
            Command::Provider(cmd) => crate::command::run_provider_command(self, cmd),
            Command::Model(cmd) => crate::command::run_model_command(self, cmd),
            Command::Session(cmd) => crate::command::run_session_command(self, cmd).await,
            Command::Debug(cmd) => crate::command::run_debug_command(self, cmd),
            Command::Quit => {
                self.quit = true;
                Ok(String::new())
            }
        }
    }

    /// Cancels the active task, drops all pending events, and resets the
    /// session and UI for a fresh start.
    async fn clear_session(&mut self) -> AnyResult<()> {
        self.cancel_task().await;
        self.tasks.clear();
        (self.send, self.recv) = unbounded_channel();
        self.session = None;
        self.rewind_item_id = None;
        let (w, h) = self.terminal.size()?;
        let ui = UiContext::new(Arc::clone(&self.tool_registry), Arc::clone(&self.cwd));
        self.chat = Chat::new(&ui, w, h, self.theme);
        Ok(())
    }

    /// Cancels the active task and resets to a fresh session with the
    /// greeting message.
    pub(crate) async fn new_session(&mut self) -> AnyResult<()> {
        self.clear_session().await?;
        self.chat.handle_update(Update::SystemMessage(WELCOME));
        Ok(())
    }

    /// Cancels the active task, resets the UI, and restores the given
    /// session's items into the chat history.
    pub(crate) async fn switch_session(&mut self, session_id: i32) -> AnyResult<()> {
        let Some(session) = Session::get_by_id(&mut self.conn, session_id)? else {
            return Err(anyhow!("no session with id {session_id}"));
        };
        if session.is_subsession() {
            return Err(anyhow!("cannot switch to session {session_id}: is a subagent session"));
        }
        let items = Item::list_by_session(&mut self.conn, session_id)?;
        self.clear_session().await?;
        self.session = Some(session);
        for item in items {
            self.send.send(AppEvent::ItemCreated { item })?;
        }
        Box::pin(self.process_pending_events()).await;
        Ok(())
    }

    pub(crate) async fn restore(&mut self) -> AnyResult<()> {
        let Some(session_id) = self.session.as_ref().map(|session| session.id) else {
            return Ok(());
        };
        self.cancel_task().await;
        self.switch_session(session_id).await
    }

    pub async fn rewind(&mut self) -> AnyResult<()> {
        self.cancel_task().await;
        let Some(session) = &self.session else {
            return Ok(());
        };
        let session_id = session.id;
        let item_id = Item::max_prompt_id(&mut self.conn, session_id, self.rewind_item_id)?;
        let Some(item_id) = item_id else { return Ok(()); };
        self.rewind_item_id = Some(item_id);
        let Some(item) = Item::get(&mut self.conn, item_id)? else { panic!("item missing"); };
        let ItemContent::UserText(text) = &item.content else { panic!("wrong item type"); };
        self.chat.handle_update(Update::Rewind { item_id });
        self.chat.handle_update(Update::SetInputText {
            text,
            scroll_to_bottom: true,
        });
        self.chat.handle_update(Update::RewindMessage(REWIND_MESSAGE));
        Ok(())
    }

    /// Processes any events sent by the active task that are still pending.
    pub async fn process_pending_events(&mut self) {
        while let Ok(event) = self.recv.try_recv() {
            self.process_event(event).await;
        }
    }

    /// Returns a root task context for spawning tasks.
    pub fn context(&self) -> TaskContext {
        TaskContext::root(
            Arc::clone(&self.tid_counter),
            self.send.clone(),
            self.db_url.clone(),
            Arc::clone(&self.tool_registry),
            Arc::clone(&self.skill_registry),
            self.client.clone(),
            Arc::clone(&self.cwd),
            Arc::clone(&self.dirs),
            Arc::clone(&self.config),
            self.mock_transport.clone(),
        )
    }

    /// Spawns a task as the current foreground task. Interrupts any currently
    /// running task.
    async fn spawn_foreground<T: Task<Output = ()>>(&mut self, task: T) {
        self.cancel_task().await;
        let handle = self.context().spawn(task);
        self.current_task = Some(handle);
    }

    /// Spawns a detached background task.
    fn spawn_background<T: Task<Output = ()>>(&mut self, task: T) -> TaskHandle<()> {
        self.context().spawn(task)
    }

    /// Cancels the active task and waits for it to complete.
    async fn cancel_task(&mut self) {
        let Some(task) = self.current_task.take() else { return };
        task.cancel();
        self.finish_task(task).await;
    }

    /// Waits for a task to finish and posts a message to the history if it was
    /// canceled.
    async fn finish_task(&mut self, task: TaskHandle<()>) {
        let tid = task.tid();
        match task.join().await {
            Ok(Ok(())) => {}
            Ok(Err(TaskError::Canceled)) => {
                let _ = self.send.send(AppEvent::Interrupted);
            }
            Err(e) => {
                // Panicked tasks never send TaskEnded, so clean up here.
                self.tasks.remove(&tid);
                log::error!("task {tid} did not end cleanly: {e}");
            }
        }
    }

    /// Awaits completion of the active task, if any.
    pub async fn await_task(&mut self) {
        if let Some(task) = self.current_task.take() {
            self.finish_task(task).await;
        }
    }

    /// Spawns a dummy task tracked as the current task, for testing.
    #[cfg(test)]
    pub(crate) async fn spawn_dummy_task(&mut self) -> crate::testing::DummyTask {
        let task = crate::testing::DummyTask::new();
        let control = task.clone();
        self.spawn_foreground(task).await;
        control
    }

    /// Spawns an agent to handle the submitted prompt.
    async fn submit_prompt(&mut self, prompt: &str) -> AnyResult<()> {
        // Delete rewound items
        // XXX: As long as we're doing hard deletes then should delete Turns
        // and Responses as well
        if let Some(rewind_item_id) = self.rewind_item_id.take()
            && let Some(session_id) = self.session.as_ref().map(|session| session.id) {
            Item::delete_from(&mut self.conn, session_id, rewind_item_id)?;
        }

        let (provider, model) = self
            .selected_model
            .clone()
            .ok_or_else(|| anyhow!("no model selected"))?;

        let prompt = prompt.to_owned();
        let (session, item) = if let Some(session) = self.session.as_ref() {
            (session.clone(), append_prompt(&mut self.conn, session.id, prompt)?)
        } else {
            let (session, item) = create_session(&mut self.conn, prompt, None)?;
            self.session = Some(session.clone());
            (session, item)
        };
        self.send.send(AppEvent::ItemCreated { item })?;

        let agent = Agent::new(session, provider, model);
        self.spawn_foreground(agent).await;

        Ok(())
    }

    pub(crate) async fn process_command(&mut self, command: &str) -> AnyResult<()> {
        if command.trim().is_empty() {
            return Ok(());
        }

        if self.command_history.push(command) {
            let session_id = self.session.as_ref().map(|session| session.id);
            CommandHistoryItem::create(&mut self.conn, session_id, command)?;
        }

        let slash_command = command.starts_with('/');
        let bang_command = command.starts_with('!');
        if slash_command || bang_command {
            let command = &command[1..];
            if slash_command {
                let output = self.process_slash_command(command).await?;
                if !output.trim().is_empty() {
                    self.chat.handle_update(Update::SystemMessage(&output));
                }
            } else {
                let task = crate::command::BangCommand::new(command.to_string());
                self.spawn_foreground(task).await;
            }
        } else {
            self.submit_prompt(command).await?;
        }

        Ok(())
    }

    fn is_current_session(&self, session_id: i32) -> bool {
        self.session.as_ref().is_none_or(|session| session.id == session_id)
    }

    pub(crate) async fn process_event(&mut self, event: AppEvent) {
        let res = match event {
            AppEvent::SubmitPrompt(cmd) => self.process_command(&cmd).await,
            AppEvent::SubmitCommand(command) => {
                match self.run_command(command).await {
                    Ok(output) => {
                        if !output.trim().is_empty() {
                            self.chat.handle_update(Update::SystemMessage(&output));
                        }
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
            AppEvent::CommandPrompt(prompt) => {
                self.chat.handle_update(Update::CommandPrompt(&prompt));
                Ok(())
            }
            AppEvent::CommandOutput(output) => {
                self.chat.handle_update(Update::CommandOutput(&output));
                Ok(())
            }
            AppEvent::DbItemCreated { item } => {
                if self.is_current_session(item.session_id)
                    && let Some(item) = Item::from_row(&item)
                {
                    self.chat.handle_update(Update::ItemCreated { item: &item });
                }
                Ok(())
            }
            AppEvent::DbItemUpdated { item } => {
                if self.is_current_session(item.session_id)
                    && let Some(item) = Item::from_row(&item)
                {
                    self.chat.handle_update(Update::ItemUpdated { item: &item });
                }
                Ok(())
            }
            AppEvent::HistoryPrev => {
                let current = self.input_text();
                if let Some(text) = self.command_history.prev_command(|| current) {
                    self.chat.handle_update(Update::SetInputText {
                        text,
                        scroll_to_bottom: false,
                    });
                }
                Ok(())
            }
            AppEvent::HistoryNext => {
                let current = self.input_text();
                if let Some(text) = self.command_history.next_command(|| current) {
                    self.chat.handle_update(Update::SetInputText {
                        text,
                        scroll_to_bottom: true,
                    });
                }
                Ok(())
            }
            AppEvent::Interrupt => {
                self.cancel_task().await;
                Ok(())
            }
            AppEvent::Interrupted => {
                self.chat.handle_update(Update::SystemMessage("Interrupted."));
                Ok(())
            }
            AppEvent::SystemMessage(msg) => {
                self.chat.handle_update(Update::SystemMessage(&msg));
                Ok(())
            }
            AppEvent::ErrorMessage(msg) => {
                self.chat.handle_update(Update::ErrorMessage(&msg));
                Ok(())
            }
            AppEvent::TaskStarted(tid) => {
                self.tasks.insert(tid);
                Ok(())
            }
            AppEvent::TaskEnded(tid) => {
                self.tasks.remove(&tid);
                if self.current_task.as_ref().is_some_and(|t| t.tid() == tid) {
                    let task = self.current_task.take().expect("current task matches");
                    self.finish_task(task).await;
                }
                Ok(())
            }
            AppEvent::ItemCreated { item } => {
                if self.is_current_session(item.session_id) {
                    self.chat.handle_update(Update::ItemCreated { item: &item });
                }
                Ok(())
            }
            AppEvent::ItemUpdated { item } => {
                if self.is_current_session(item.session_id) {
                    self.chat.handle_update(Update::ItemUpdated { item: &item });
                }
                Ok(())
            }
        };
        if let Err(e) = res {
            self.chat
                .handle_update(Update::ErrorMessage(&e.to_string()));
        }
    }

    #[cfg(test)]
    pub(crate) fn drain_events(&mut self) -> Vec<AppEvent> {
        let mut result = Vec::new();
        while let Ok(event) = self.recv.try_recv() {
            result.push(event);
        }
        result
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.release_terminal();
    }
}

impl DataQuery for App {
    fn query_field<'a>(&'a self, field: &str) -> Result<QueryField<'a>, QueryError> {
        match field {
            "" => Ok(QueryField::Value(json!({
                "chat": self.query("/chat")?,
                "selected_model": self.query("/selected_model")?,
                "db_url": self.query("/db_url")?,
                "session": self.query("/session")?,
                "tool_registry": self.query("/tool_registry")?,
                "current_task": self.query("/current_task")?,
                "task_count": self.query("/task_count")?,
                "command_history": self.query("/command_history")?,
                "command_history_pos": self.query("/command_history_pos")?,
                "buffered_command": self.query("/buffered_command")?,
            }))),
            "chat" => Ok(QueryField::DataQuery(&self.chat)),
            "selected_model" => match self.selected_model.as_ref() {
                Some((_, model)) => Ok(QueryField::DataQuery(model)),
                None => Ok(QueryField::Value(json!(null))),
            },
            "db_url" => Ok(QueryField::Value(json!(self.db_url))),
            "session" => match self.session.as_ref() {
                Some(session) => Ok(QueryField::DataQuery(session)),
                None => Ok(QueryField::Value(json!(null))),
            },
            "tool_registry" => Ok(QueryField::DataQuery(&*self.tool_registry)),
            "current_task" => Ok(QueryField::Value(json!(
                self.current_task.as_ref().map(|t| t.tid())
            ))),
            "task_count" => Ok(QueryField::Value(json!(self.tasks.len()))),
            "command_history" => Ok(QueryField::Value(
                self.command_history.query("/command_history")?,
            )),
            "command_history_pos" => Ok(QueryField::Value(
                self.command_history.query("/command_history_pos")?,
            )),
            "buffered_command" => Ok(QueryField::Value(
                self.command_history.query("/buffered_command")?,
            )),
            _ => Err(QueryError::InvalidField(field.to_string())),
        }
    }
}

/// Runs the app.
pub async fn run() -> AnyResult<()> {
    let mut app = App::new()?;
    let result = AssertUnwindSafe(app.run()).catch_unwind().await;
    drop(app);

    // Handle panic
    result.unwrap_or_else(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned());
        Err(match message {
            Some(message) => anyhow!(message),
            None => anyhow!(
                "unknown error occurred. check log files. you may find \
                more details if you redirect stderr to a file."
            ),
        })
    })
}

#[cfg(test)]
mod tests {
    use crate::config::{McpConfig, McpServerConfig, McpServerConfigType};

    use super::*;

    #[test]
    fn test_write_config() {
        let mut env = Environment::new().unwrap();
        env.write_config(&Config {
            mcp: McpConfig {
                server: vec![McpServerConfig {
                    name: "http".to_owned(),
                    type_: McpServerConfigType::Http {
                        url: "http://localhost:1234".parse().unwrap(),
                    },
                    enabled: false,
                    command: vec![],
                    include: None,
                    exclude: vec![],
                }],
            },
            ..Default::default()
        }).unwrap();
        let config = Config::load(&env.dirs).unwrap();
        assert_eq!(config.mcp.server.len(), 1);
        assert_eq!(config.mcp.server[0].name, "http");
        let McpServerConfigType::Http { url } = &config.mcp.server[0].type_ else { panic!() };
        assert_eq!(url.as_str(), "http://localhost:1234/")
    }
}
