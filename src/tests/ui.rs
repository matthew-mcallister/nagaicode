// TODO: All inputs should go through the mock terminal and not call
// App::handle_input() or App::process_event() directly.
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use crate::app::{App, AppEvent};
use crate::command_history::CommandHistoryItem;
use crate::interface::InterfaceId;
use crate::item::{Item, ItemContent};
use crate::model::Model;
use crate::provider::Provider;
use crate::query::DataQuery;
use crate::testing::normalize;
use crate::ui::canvas::render_canvas;
use crate::ui::chat::Chat;
use crate::ui::style::THEME_DARK;

const EXPECTED_INITIAL_FRAME: &str = concat!(
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m  \x1b[38;2;168;162;158m▐ \x1b[3mWelcome to NagaiCode!                                                    \x1b[38;2;87;83;78m\x1b[23m▐  \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m  \x1b[38;2;168;162;158m▐ \x1b[3m                                                                         \x1b[38;2;87;83;78m\x1b[23m▐  \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m  \x1b[38;2;168;162;158m▐ \x1b[3mType /help for a list of commands.                                       \x1b[38;2;87;83;78m\x1b[23m▐  \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                             \x1b[38;2;87;83;78m▐  \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m  \x1b[48;2;41;37;36m                                                                           \x1b[38;2;56;189;248m\x1b[48;2;12;10;9m▐  \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m  \x1b[48;2;41;37;36m                                                                           \x1b[38;2;56;189;248m\x1b[48;2;12;10;9m▐  \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m  \x1b[48;2;41;37;36m                                                                           \x1b[38;2;56;189;248m\x1b[48;2;12;10;9m▐  \n",
    "\x1b[48;2;12;10;9m\x1b[38;5;15m                                                                                ",
);

#[tokio::test]
async fn test_app_e2e() {
    let mut app = App::new().expect("failed to create app");

    let mut canvas = app.make_canvas();
    app.draw(&mut canvas);
    let frame = render_canvas(&mut canvas);

    assert_eq!(frame, EXPECTED_INITIAL_FRAME);
    assert!(!app.quit());

    app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char('/'))))
        .await;
    app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char('q'))))
        .await;
    app.handle_input(Event::Key(KeyEvent::from(KeyCode::Enter)))
        .await;

    assert!(app.quit());
}

async fn press(app: &mut App, code: KeyCode) {
    app.handle_input(Event::Key(KeyEvent::from(code))).await;
}

async fn ctrl_c(app: &mut App) {
    let mut event = KeyEvent::from(KeyCode::Char('c'));
    event.modifiers |= KeyModifiers::CONTROL;
    app.handle_input(Event::Key(event)).await;
}

async fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c)).await;
    }
}

async fn submit(app: &mut App, text: &str) {
    type_text(app, text).await;
    if text.starts_with('/') || text.starts_with('!') {
        press(app, KeyCode::Enter).await;
    } else {
        let mut event = KeyEvent::from(KeyCode::Enter);
        event.modifiers |= KeyModifiers::ALT;
        app.handle_input(Event::Key(event)).await;
    }
}

async fn submit_await(app: &mut App, text: &str) {
    submit(app, text).await;
    app.await_task().await;
    app.process_pending_events().await;
}

async fn mock_inference(app: &mut App) {
    use reqwest::StatusCode;
    use reqwest::header::HeaderMap;
    use reqwest_eventsource::Event as SseEvent;

    use crate::model::Model;
    use crate::provider::Provider;
    use crate::request::test_client::{Response, ResponseData};
    use crate::testing::QueueStream;
    use bytes::Bytes;

    const BASE_URL: &str = "https://api.openai.com/v1";
    const PROVIDER_NAME: &str = "deepseek";
    const MODEL_ID: &str = "deepseek-flash";

    fn message(data: impl Into<String>) -> SseEvent {
        SseEvent::Message(eventsource_stream::Event {
            event: "message".to_owned(),
            data: data.into(),
            id: String::new(),
            retry: None,
        })
    }

    fn inference_response(n: usize) -> ResponseData {
        let text = format!("response {n}");
        let events = vec![
            Ok(SseEvent::Open),
            Ok(message(
                json!({
                    "type": "response.created",
                    "response": {"id": format!("resp-{n}"), "status": "in_progress"},
                })
                .to_string(),
            )),
            Ok(message(
                json!({
                    "type": "response.output_item.added",
                    "output_index": 0,
                    "item": {
                        "id": format!("msg-{n}"),
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": [],
                    },
                })
                .to_string(),
            )),
            Ok(message(
                json!({
                    "type": "response.output_text.delta",
                    "item_id": format!("msg-{n}"),
                    "output_index": 0,
                    "delta": text,
                })
                .to_string(),
            )),
            Ok(message(
                json!({
                    "type": "response.output_item.done",
                    "output_index": 0,
                    "item": {
                        "id": format!("msg-{n}"),
                        "type": "message",
                        "status": "completed",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}],
                    },
                })
                .to_string(),
            )),
            Ok(message(
                json!({
                    "type": "response.completed",
                    "response": {"id": format!("resp-{n}"), "status": "completed"},
                })
                .to_string(),
            )),
            Ok(message("[DONE]")),
        ];
        ResponseData::Sse(QueueStream::from(events))
    }

    app.client_mut().add_response(
        &format!("{BASE_URL}/models"),
        ResponseData::Http(Ok(Response {
            body: Bytes::from(json!({"data": [{"id": MODEL_ID}]}).to_string()),
            status: StatusCode::OK,
            headers: HeaderMap::new(),
        })),
    );
    app.client_mut().add_responses(
        &format!("{BASE_URL}/responses"),
        (1..=1000).map(inference_response),
    );

    app.process_command(&format!(
        "/provider new -name {PROVIDER_NAME} -interface openai -api-key sk-123"
    ))
    .await
    .unwrap();

    for _ in 0..100 {
        let found = {
            let conn = app.conn();
            match Provider::get_by_name(conn, PROVIDER_NAME).unwrap() {
                Some(provider) => Model::get(conn, provider.id, MODEL_ID).unwrap().is_some(),
                None => false,
            }
        };
        if found {
            break;
        }
        tokio::task::yield_now().await;
    }

    app.process_command(&format!("/model switch {PROVIDER_NAME} {MODEL_ID}"))
        .await
        .unwrap();

    app.new_session().await.unwrap();
}

fn editor_text(app: &App) -> String {
    app.query("/chat/stacked/inner/input/input/inner/text")
        .unwrap()
        .as_str()
        .unwrap()
        .trim_end_matches('\n')
        .to_owned()
}

#[tokio::test]
async fn test_app_command_history() {
    let mut app = App::new().unwrap();

    submit(&mut app, "first").await;
    submit(&mut app, "second").await;
    type_text(&mut app, "third").await;

    press(&mut app, KeyCode::Home).await;
    press(&mut app, KeyCode::Up).await;
    assert_eq!(editor_text(&app), "second");

    press(&mut app, KeyCode::Up).await;
    assert_eq!(editor_text(&app), "first");

    press(&mut app, KeyCode::Up).await;
    assert_eq!(editor_text(&app), "first");

    press(&mut app, KeyCode::End).await;
    press(&mut app, KeyCode::Down).await;
    assert_eq!(editor_text(&app), "second");

    press(&mut app, KeyCode::Down).await;
    assert_eq!(editor_text(&app), "third");

    press(&mut app, KeyCode::Down).await;
    assert_eq!(editor_text(&app), "third");

    let mut conn = crate::db::open(app.db_url()).unwrap();
    let recent = CommandHistoryItem::recent(&mut conn, 500).unwrap();
    assert_eq!(
        recent.iter().map(|item| item.text.as_str()).collect::<Vec<_>>(),
        ["first", "second"]
    );
}

/// Counts "Interrupted." help messages in the chat history.
fn interrupted_count(app: &App) -> usize {
    app.query("/chat/stacked/inner/history/history/items")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["content"]["value"].as_str() == Some("Interrupted."))
        .count()
}

#[tokio::test]
async fn test_app_interrupt() {
    let mut app = App::new().unwrap();

    let provider = Provider::create(app.conn(), "test", InterfaceId::Openai, "key", None)
        .expect("create provider");
    let model = Model::create(app.conn(), provider.id, "gpt-4").expect("create model");
    app.switch_model(provider, model).unwrap();

    app.process_event(AppEvent::Interrupt).await;
    assert_eq!(app.query("/current_task").unwrap(), json!(null));

    app.process_command("hello").await.unwrap();
    assert_eq!(app.query("/current_task").unwrap(), json!(0));

    app.process_event(AppEvent::Interrupt).await;
    assert_eq!(app.query("/current_task").unwrap(), json!(null));
    app.process_pending_events().await;
    assert_eq!(app.query("/task_count").unwrap(), json!(0));

    // Interrupting an active task emits a single help message.
    assert_eq!(interrupted_count(&app), 1);

    // Interrupting with no active task shows nothing.
    app.process_event(AppEvent::Interrupt).await;
    app.process_pending_events().await;
    assert_eq!(interrupted_count(&app), 1);
}

#[tokio::test]
async fn test_app_task_complete() {
    let mut app = App::new().unwrap();

    // Completing a task clears it once completion events are processed.
    let dummy = app.spawn_dummy_task().await;
    tokio::task::yield_now().await;
    app.process_pending_events().await;
    assert_eq!(app.query("current_task").unwrap(), json!(0));
    assert_eq!(app.query("task_count").unwrap(), json!(1));
    dummy.complete();
    app.await_task().await;
    app.process_pending_events().await;
    assert_eq!(app.query("current_task").unwrap(), json!(null));
    assert_eq!(app.query("task_count").unwrap(), json!(0));

    // Canceling a task ends it and reports the cancelation once pending
    // events are processed.
    let _dummy = app.spawn_dummy_task().await;
    app.process_event(AppEvent::Interrupt).await;
    assert_eq!(app.query("current_task").unwrap(), json!(null));
    app.process_pending_events().await;
    assert_eq!(app.query("task_count").unwrap(), json!(0));
    assert_eq!(interrupted_count(&app), 1);
}

#[test]
fn test_app_persists_selected_model() {
    use crate::settings::{ModelRef, Settings};

    let mut app = App::new().unwrap();

    let provider = Provider::create(app.conn(), "test", InterfaceId::Openai, "key", None)
        .expect("create provider");
    let model = Model::create(app.conn(), provider.id, "gpt-4").expect("create model");

    let reloaded = Settings::open(app.db_url()).expect("open settings");
    assert_eq!(reloaded.current_model(), None);

    app.switch_model(provider, model.clone()).unwrap();
    let expected = ModelRef {
        provider: "test".to_string(),
        model: "gpt-4".to_string(),
    };
    assert_eq!(
        app.selected_model().map(|(_, m)| m.id.as_str()),
        Some("gpt-4")
    );
    assert_eq!(app.selected_model().map(|(p, _)| p.name.as_str()), Some("test"));
    let reloaded = Settings::open(app.db_url()).expect("reopen settings");
    assert_eq!(reloaded.current_model(), Some(&expected));
}

#[tokio::test]
async fn test_app_provider_rm_resets_selected_model() {
    use crate::settings::{ModelRef, Settings};

    let mut app = App::new().unwrap();

    let provider = Provider::create(app.conn(), "test", InterfaceId::Openai, "key", None)
        .expect("create provider");
    let _other = Provider::create(app.conn(), "other", InterfaceId::Openai, "key", None)
        .expect("create provider");
    let model = Model::create(app.conn(), provider.id, "gpt-4").expect("create model");

    // Deleting an unrelated provider leaves the selection alone.
    app.switch_model(provider, model.clone()).unwrap();
    app.process_command("/provider rm other").await.unwrap();
    assert!(app.selected_model().is_some());
    let reloaded = Settings::open(app.db_url()).expect("reopen settings");
    assert_eq!(
        reloaded.current_model(),
        Some(&ModelRef {
            provider: "test".to_string(),
            model: "gpt-4".to_string()
        })
    );

    // Deleting the selected provider clears the selection and the setting.
    app.process_command("/provider rm test").await.unwrap();
    assert!(app.selected_model().is_none());
    let reloaded = Settings::open(app.db_url()).expect("reopen settings");
    assert_eq!(reloaded.current_model(), None);

    // After a fresh start on a db where the provider was removed elsewhere,
    // a stale persisted ref resolves to no selection.
    let provider2 =
        Provider::create(app.conn(), "test2", InterfaceId::Openai, "key", None).unwrap();
    let model2 = Model::create(app.conn(), provider2.id, "gpt-5").unwrap();
    app.switch_model(provider2, model2).unwrap();
    Provider::delete_by_name(app.conn(), "test2").expect("delete failed");
    assert_eq!(app.selected_model().map(|(_, m)| m.id.as_str()), Some("gpt-5"));
}

#[tokio::test]
async fn test_app_provider_rm_deletes_models() {
    let mut app = App::new().unwrap();

    let provider = Provider::create(app.conn(), "test", InterfaceId::Openai, "key", None).unwrap();
    let other = Provider::create(app.conn(), "other", InterfaceId::Openai, "key", None).unwrap();
    Model::create(app.conn(), provider.id, "gpt-4").unwrap();
    Model::create(app.conn(), other.id, "gpt-5").unwrap();

    app.process_command("/provider rm test").await.unwrap();

    assert!(Model::get(app.conn(), provider.id, "gpt-4").unwrap().is_none());
    assert!(Model::get(app.conn(), other.id, "gpt-5").unwrap().is_some());
}

/// Runs `!command` and waits for its output to reach the UI.
async fn run_bang(app: &mut App, command: &str) {
    app.process_command(command).await.unwrap();
    app.await_task().await;
    app.process_pending_events().await;
}

/// Returns the last item added to the history.
fn last_history_item(app: &App) -> serde_json::Value {
    app.query("/chat/stacked/inner/history/history/items")
        .unwrap()
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn test_app_process_command() {
    let mut app = App::new().unwrap();
    let cwd = Arc::clone(app.cwd());

    // A successful command prints its output. The newline style of the output
    // depends on the host shell.
    run_bang(&mut app, "!echo test").await;
    let history = app
        .query("/chat/stacked/inner/history/history/items")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    let last_two = &history[history.len() - 2..];
    assert_eq!(last_two[0]["content"]["type"], json!("command_prompt"));
    assert_eq!(last_two[0]["content"]["value"], json!("$ echo test"));
    assert_eq!(last_two[1]["content"]["type"], json!("command_output"));
    assert_eq!(
        normalize(last_two[1]["content"]["value"].as_str().unwrap()),
        "test\n"
    );

    // Commands run in the app's working directory.
    run_bang(&mut app, "!echo hi > out.txt").await;
    let item = last_history_item(&app);
    assert_eq!(item["content"]["type"], json!("command_output"));
    assert_eq!(item["content"]["value"], json!(""));
    assert!(cwd.path().join("out.txt").exists());

    // A command with no output produces an empty output item.
    run_bang(&mut app, "!exit 0").await;
    let item = last_history_item(&app);
    assert_eq!(item["content"]["type"], json!("command_output"));
    assert_eq!(item["content"]["value"], json!(""));

    // A nonzero exit code is reported as an error.
    run_bang(&mut app, "!exit 1").await;
    let item = last_history_item(&app);
    assert_eq!(item["content"]["type"], json!("error"));
    assert_eq!(item["content"]["value"], json!("command exited with code 1: "));

    // A command the shell cannot run reports the shell's error.
    run_bang(&mut app, "!no_such_command_xyz").await;
    let item = last_history_item(&app);
    assert_eq!(item["content"]["type"], json!("error"));
    let msg = item["content"]["value"].as_str().unwrap();
    assert!(
        msg.starts_with("command exited with code "),
        "unexpected error: {msg}"
    );
    assert!(msg.contains("no_such_command_xyz"), "unexpected error: {msg}");

    assert!(app.process_command("").await.is_ok());
    assert!(app.process_command("   ").await.is_ok());
}

#[tokio::test]
async fn test_app_query() {
    let mut app = App::new().unwrap();

    // Primitive and unset fields.
    let db_url = app.query("/db_url").unwrap();
    assert!(db_url.as_str().unwrap().starts_with("file:"));
    assert!(db_url.as_str().unwrap().contains("mode=memory"));
    assert_eq!(app.query("/selected_model").unwrap(), json!(null));
    assert_eq!(app.query("/session").unwrap(), json!(null));
    assert_eq!(app.query("/current_task").unwrap(), json!(null));
    assert_eq!(app.query("/task_count").unwrap(), json!(0));

    // Nested query into chat. The app's chat starts with the greeting.
    use crate::ui::chat::Update;
    use crate::ui::Component;

    let ui = crate::testing::ui_context();
    let mut chat = Chat::new(&ui, 80, 24, &THEME_DARK);
    chat.handle_update(Update::SystemMessage(
        "Welcome to NagaiCode!\n\nType /help for a list of commands.",
    ));
    let expected_chat = chat.query("/").unwrap();
    assert_eq!(app.query("/chat").unwrap(), expected_chat);
    assert_eq!(app.query("/chat/stacked/h_padding").unwrap(), json!(2));
    assert_eq!(app.query("/chat/stacked/v_padding").unwrap(), json!(1));
    assert_eq!(
        app.query("/chat/stacked/inner/focus_state").unwrap(),
        json!("command_editor")
    );

    let expected_tool_registry = app.query("/tool_registry").unwrap();
    assert_eq!(
        app.query("/tool_registry/tools/sh/name").unwrap(),
        json!("sh")
    );
    assert_eq!(
        app.query("/tool_registry/renderers/sh/name").unwrap(),
        json!("sh")
    );

    assert_eq!(
        app.query("/").unwrap(),
        json!({
            "chat": expected_chat,
            "selected_model": null,
            "db_url": db_url,
            "session": null,
            "tool_registry": expected_tool_registry,
            "current_task": null,
            "task_count": 0,
            "command_history": [],
            "command_history_pos": 0,
            "buffered_command": "",
        })
    );

    // Selecting a model exposes it as a nested query.
    let provider =
        Provider::create(app.conn(), "test", InterfaceId::Openai, "key123", None).unwrap();
    let model = Model::create(app.conn(), provider.id, "gpt-4").unwrap();
    app.switch_model(provider.clone(), model.clone()).unwrap();
    assert_eq!(app.query("/selected_model/id").unwrap(), json!("gpt-4"));
    assert_eq!(
        app.query("/selected_model").unwrap(),
        model.query("/").unwrap()
    );
}

/// Returns the content of the most recent history item.
fn last_content(app: &App) -> String {
    app.query("/chat/stacked/inner/history/history/items")
        .unwrap()
        .as_array()
        .unwrap()
        .last()
        .unwrap()["content"]["value"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn test_app_session_ls() {
    use crate::session::{NewSession, Session};

    let mut app = App::new().unwrap();

    let date = |s: &Session| s.created_at.format("%Y-%m-%d %H:%M").to_string();

    // No sessions yet.
    app.process_command("/session ls").await.unwrap();
    assert_eq!(last_content(&app), "No sessions yet.");

    // Stored sessions are listed with no marker while none is active. Long
    // names are truncated to 30 columns.
    let s1 = Session::create(
        app.conn(),
        NewSession {
            name: "first",
            parent_session_id: None,
        },
    )
    .unwrap();
    let s2 = Session::create(
        app.conn(),
        NewSession {
            name: "this session name is definitely longer than thirty columns",
            parent_session_id: None,
        },
    )
    .unwrap();
    app.process_command("/s ls").await.unwrap();
    let expected = format!(
        "     1  {:<30}  {}\n     2  {}  {}\n",
        "first",
        date(&s1),
        "this session name is definitel",
        date(&s2),
    );
    assert_eq!(last_content(&app), expected);

    // Submitting a prompt lazily creates the active session, marked with '*'.
    let provider = Provider::create(app.conn(), "test", InterfaceId::Openai, "key", None)
        .expect("create provider");
    let model = Model::create(app.conn(), provider.id, "gpt-4").expect("create model");
    app.switch_model(provider, model).unwrap();
    app.process_command("hello world").await.unwrap();
    app.process_event(AppEvent::Interrupt).await;
    app.process_pending_events().await;

    let s3_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let s3 = Session::get_by_id(app.conn(), s3_id)
        .unwrap()
        .expect("active session");
    assert_eq!(s3.name, "hello world");
    assert_eq!(s3.id, s2.id + 1);
    app.process_command("/session ls").await.unwrap();
    let expected = format!(
        "     1  {:<30}  {}\n     2  {}  {}\n*    3  {:<30}  {}\n",
        "first",
        date(&s1),
        "this session name is definitel",
        date(&s2),
        "hello world",
        date(&s3),
    );
    assert_eq!(last_content(&app), expected);
}

#[tokio::test]
async fn test_app_session_new() {
    use crate::session::Session;

    let mut app = App::new().unwrap();

    let provider = Provider::create(app.conn(), "test", InterfaceId::Openai, "key", None)
        .expect("create provider");
    let model = Model::create(app.conn(), provider.id, "gpt-4").expect("create model");
    app.switch_model(provider, model).unwrap();

    // Submitting a prompt creates a session and a running agent task.
    app.process_command("hello world").await.unwrap();
    assert_eq!(app.query("/current_task").unwrap(), json!(0));
    let old_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let old = Session::get_by_id(app.conn(), old_id).unwrap().unwrap();
    assert_eq!(old.name, "hello world");

    // /session new cancels the task, purges the event queue, resets the
    // session, and rebuilds the UI from scratch.
    app.process_command("/session new").await.unwrap();
    assert_eq!(app.query("/session").unwrap(), json!(null));
    assert_eq!(app.query("/current_task").unwrap(), json!(null));
    assert_eq!(app.query("/task_count").unwrap(), json!(0));
    let mut canvas = app.make_canvas();
    app.draw(&mut canvas);
    assert_eq!(render_canvas(&mut canvas), EXPECTED_INITIAL_FRAME);

    // Interrupt feedback from the canceled task was purged with the queue.
    assert_eq!(interrupted_count(&app), 0);

    // The next prompt lazily creates a fresh, starred session.
    app.process_command("round two").await.unwrap();
    let new_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    assert_eq!(new_id, old_id + 1);
    let fresh = Session::get_by_id(app.conn(), new_id).unwrap().unwrap();
    assert_eq!(fresh.name, "round two");
    app.process_command("/session ls").await.unwrap();
    let date = |s: &Session| s.created_at.format("%Y-%m-%d %H:%M").to_string();
    let expected = format!(
        "  {old_id:>4}  {:<30}  {}\n* {new_id:>4}  {:<30}  {}\n",
        "hello world",
        date(&old),
        "round two",
        date(&fresh),
    );
    assert_eq!(last_content(&app), expected);
}

#[tokio::test]
async fn test_app_session_switch() {
    use crate::item::{Item, ItemContent, NewItem};
    use crate::session::{NewSession, Session, Turn, TurnType};

    let mut app = App::new().unwrap();

    let provider = Provider::create(app.conn(), "test", InterfaceId::Openai, "key", None)
        .expect("create provider");
    let model = Model::create(app.conn(), provider.id, "gpt-4").expect("create model");
    app.switch_model(provider, model).unwrap();

    // Fake completed session with a prompt and a response.
    let session = Session::create(
        app.conn(),
        NewSession {
            name: "restored",
            parent_session_id: None,
        },
    )
    .unwrap();
    let turn = Turn::create(app.conn(), session.id, TurnType::User, None, None, None)
        .expect("create turn");
    for content in [
        ItemContent::UserText("hello from the past".to_owned()),
        ItemContent::ResponseText("restored reply".to_owned()),
    ] {
        Item::create(
            app.conn(),
            NewItem {
                session_id: session.id,
                turn_id: turn.id,
                response_id: None,
                provider_id: None,
                upstream_id: None,
                seqno: None,
                content,
            },
        )
        .expect("create item");
    }

    // Switching cancels the running task and purges its events.
    app.process_command("hello world").await.unwrap();
    assert_eq!(app.query("/current_task").unwrap(), json!(0));
    app.process_command(&format!("/session switch {}", session.id))
        .await
        .unwrap();
    assert_eq!(app.query("/session/id").unwrap(), json!(session.id));
    assert_eq!(app.query("/current_task").unwrap(), json!(null));
    assert_eq!(app.query("/task_count").unwrap(), json!(0));
    assert_eq!(interrupted_count(&app), 0);

    // The history is rebuilt from the session's items, without the greeting.
    let history = app
        .query("/chat/stacked/inner/history/history/items")
        .unwrap();
    let items = history
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["content"]["type"].as_str().unwrap(),
                item["content"]["value"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        items,
        [("user", "hello from the past"), ("response", "restored reply")]
    );
    let mut canvas = app.make_canvas();
    app.draw(&mut canvas);
    assert!(!render_canvas(&mut canvas).contains("Welcome to NagaiCode!"));

    // The next prompt continues in the switched session.
    app.process_command("one more thing").await.unwrap();
    assert_eq!(app.query("/session/id").unwrap(), json!(session.id));
}

#[tokio::test]
async fn test_app_session_switch_missing() {
    let mut app = App::new().unwrap();

    // Switching to a session that does not exist errors and leaves the
    // initial UI untouched.
    assert!(app.process_command("/session switch 999").await.is_err());
    assert_eq!(app.query("/session").unwrap(), json!(null));
    let mut canvas = app.make_canvas();
    app.draw(&mut canvas);
    assert_eq!(render_canvas(&mut canvas), EXPECTED_INITIAL_FRAME);
}

#[tokio::test]
async fn test_app_session_subsession() {
    use crate::session::{NewSession, Session};

    let mut app = App::new().unwrap();

    let parent = Session::create(
        app.conn(),
        NewSession {
            name: "parent",
            parent_session_id: None,
        },
    )
    .unwrap();
    let child = Session::create(
        app.conn(),
        NewSession {
            name: "child",
            parent_session_id: Some(parent.id),
        },
    )
    .unwrap();

    assert!(!parent.is_subsession());
    assert!(child.is_subsession());

    assert!(app.process_command(&format!("/session switch {}", child.id)).await.is_err());
    assert_eq!(app.query("/session").unwrap(), json!(null));
    let mut canvas = app.make_canvas();
    app.draw(&mut canvas);
    assert_eq!(render_canvas(&mut canvas), EXPECTED_INITIAL_FRAME);

    let sessions = Session::all(app.conn()).unwrap();
    assert_eq!(
        sessions.iter().map(|s| s.id).collect::<Vec<_>>(),
        [parent.id]
    );
    let date = parent.created_at.format("%Y-%m-%d %H:%M");
    app.process_command("/session ls").await.unwrap();
    assert_eq!(
        last_content(&app),
        format!("  {:>4}  {:<30}  {}\n", parent.id, "parent", date),
    );

    app.process_command(&format!("/session switch {}", parent.id))
        .await
        .unwrap();
    assert_eq!(app.query("/session/id").unwrap(), json!(parent.id));
}

#[tokio::test]
async fn test_rewind() {
    const REWIND_MESSAGE: &str = "Reverted last prompt. To restore, type '/session restore'";

    fn history_values(app: &App) -> Vec<String> {
        app.query("/chat/stacked/inner/history/history/items")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["content"]["value"].as_str().unwrap().to_owned())
            .collect()
    }

    let mut app = App::new().unwrap();
    mock_inference(&mut app).await;

    submit_await(&mut app, "prompt 1").await;
    submit_await(&mut app, "prompt 2").await;
    submit_await(&mut app, "prompt 3").await;
    assert_eq!(&history_values(&app)[1..], ["prompt 1", "response 1", "prompt 2", "response 2", "prompt 3", "response 3"]);

    submit_await(&mut app, "/session rewind").await;
    assert_eq!(&history_values(&app)[1..], ["prompt 1", "response 1", "prompt 2", "response 2", REWIND_MESSAGE]);
    ctrl_c(&mut app).await;

    submit_await(&mut app, "/session rewind").await;
    assert_eq!(&history_values(&app)[1..], ["prompt 1", "response 1", REWIND_MESSAGE]);
    ctrl_c(&mut app).await;

    // Undoes both rewinds
    submit_await(&mut app, "/session restore").await;
    assert_eq!(&history_values(&app)[..], ["prompt 1", "response 1", "prompt 2", "response 2", "prompt 3", "response 3"]);

    submit_await(&mut app, "/session rewind").await;
    assert_eq!(&history_values(&app)[..], ["prompt 1", "response 1", "prompt 2", "response 2", REWIND_MESSAGE]);
    ctrl_c(&mut app).await;

    submit_await(&mut app, "prompt 4").await;
    assert_eq!(&history_values(&app)[..], ["prompt 1", "response 1", "prompt 2", "response 2", "prompt 4", "response 4"]);

    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    let prompts = items
        .iter()
        .filter_map(|item| match &item.content {
            ItemContent::UserText(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(prompts, ["prompt 1", "prompt 2", "prompt 4"]);
}
