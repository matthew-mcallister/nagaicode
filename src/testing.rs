//! Testing common code

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::task::Poll;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use diesel::SqliteConnection;
use futures::{Stream, pin_mut};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedSender;

use crate::app::{App, AppEvent};
use crate::config::Config;
use crate::interface::InterfaceId;
use crate::model::Model;
use crate::provider::Provider;
use crate::task::{Task, TaskContext};
use crate::tools::ToolRegistry;
use crate::item::{Item, ItemContent, NewItem, ToolCallContent, ToolCompletion, ToolOutput};
use crate::session::{NewSession, Session, Turn, TurnType};
use crate::skills::SkillRegistry;
use crate::ui::UiContext;

pub fn tool_registry() -> Arc<ToolRegistry> {
    Arc::new(ToolRegistry::new(&crate::tools::ToolCreateArgs))
}

pub fn toy_mcp_bin() -> &'static str {
    let bin = env!("TOY_MCP_BIN");
    assert!(
        Path::new(bin).exists(),
        "test dependency not found: '{bin}'; run `{}` first.",
        toy_mcp_build_command(),
    );
    bin
}

fn toy_mcp_build_command() -> String {
    match env!("CARGO_PROFILE") {
        "debug" => "cargo build --bin toy_mcp".to_owned(),
        "release" => "cargo build --release --bin toy_mcp".to_owned(),
        profile => format!("cargo build --profile {profile} --bin toy_mcp"),
    }
}

pub fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}

pub fn normalize_json(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(normalize(text)),
        Value::Array(items) => {
            Value::Array(items.iter().map(normalize_json).collect())
        }
        Value::Object(fields) => Value::Object(
            fields.iter()
                .map(|(key, value)| (key.clone(), normalize_json(value)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

pub fn init_app(app: &mut App) {
    let provider = Provider::create(
        app.conn(),
        "test",
        InterfaceId::Openai,
        "sk-test",
        Some("https://example.test/v1"),
    )
    .unwrap();
    let model = Model::create(app.conn(), provider.id, "gpt-4").unwrap();
    app.switch_model(provider, model).unwrap();
}

pub async fn press(app: &mut App, code: KeyCode) {
    app.handle_input(Event::Key(KeyEvent::from(code))).await;
}

pub async fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c)).await;
    }
}

pub async fn submit(app: &mut App, text: &str) {
    type_text(app, text).await;
    if text.starts_with('/') || text.starts_with('!') {
        press(app, KeyCode::Enter).await;
    } else {
        let mut event = KeyEvent::from(KeyCode::Enter);
        event.modifiers |= KeyModifiers::ALT;
        app.handle_input(Event::Key(event)).await;
    }
}

pub async fn submit_await(app: &mut App, text: &str) {
    submit(app, text).await;
    app.await_task().await;
    app.process_pending_events().await;
}

pub fn session_turn(conn: &mut SqliteConnection) -> (Session, Turn) {
    let session = Session::create(
        conn,
        NewSession {
            name: "Session",
            parent_session_id: None,
        },
    ).unwrap();
    let turn = Turn::create(conn, session.id, TurnType::Assistant, None, None, None)
        .unwrap();
    (session, turn)
}

pub fn tool_call(
    conn: &mut SqliteConnection,
    turn: &Turn,
    name: &str,
    call_id: &str,
    args: Value,
    output: Option<ToolOutput>,
) -> Item {
    Item::create(
        conn,
        NewItem {
            session_id: turn.session_id,
            turn_id: turn.id,
            response_id: None,
            provider_id: None,
            upstream_id: None,
            seqno: None,
            content: ItemContent::ToolCall(ToolCallContent {
                tool_name: name.to_owned(),
                call_id: call_id.to_owned(),
                args,
                completion: output.map(|output| ToolCompletion {
                    renderer: name.to_owned(),
                    output,
                }),
            }),
        },
    ).unwrap()
}

pub fn ui_context() -> UiContext {
    UiContext::new(tool_registry(), Arc::new(crate::cwd::cwd()))
}

pub fn task_context(sender: UnboundedSender<AppEvent>) -> TaskContext {
    let dirs = Arc::new(crate::config::Dirs::new().unwrap());
    let config = Arc::new(Config::load(&dirs).unwrap());
    TaskContext::root(
        Arc::new(AtomicU64::new(0)),
        sender,
        crate::db::memory_url(),
        tool_registry(),
        Arc::new(SkillRegistry::new()),
        crate::request::DefaultClient::default(),
        Arc::new(crate::cwd::cwd()),
        dirs,
        config,
        None,
    )
}

/// A task that does nothing until it is signaled to complete. Used for
/// testing task lifecycle behavior.
#[derive(Clone)]
pub struct DummyTask {
    complete: Arc<Notify>,
}

impl Default for DummyTask {
    fn default() -> Self {
        Self::new()
    }
}

impl DummyTask {
    /// Creates a new dummy task.
    pub fn new() -> Self {
        Self {
            complete: Arc::new(Notify::new()),
        }
    }

    /// Signals the task to complete successfully.
    pub fn complete(&self) {
        self.complete.notify_one();
    }
}

impl Task for DummyTask {
    type Output = ();

    async fn run(self, _context: &mut TaskContext) {
        self.complete.notified().await;
    }
}

/// Simulates an async stream by yielding from a queue.
#[derive(Clone, Debug)]
pub struct QueueStream<E>(pub VecDeque<E>);

impl<E> Default for QueueStream<E> {
    fn default() -> Self {
        Self(Default::default())
    }
}

impl<E> Unpin for QueueStream<E> {}

impl<E, T> From<T> for QueueStream<E>
where
    VecDeque<E>: From<T>,
{
    fn from(value: T) -> Self {
        Self(value.into())
    }
}

impl<E> Stream for QueueStream<E> {
    type Item = E;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        let this = self;
        pin_mut!(this);
        Poll::Ready(this.0.pop_front())
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.0.len(), Some(self.0.len()))
    }
}
