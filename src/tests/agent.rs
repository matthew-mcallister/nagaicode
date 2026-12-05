// TODO: need a testing framework that drastically simplifies setup and
// assertions for agent tasks
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use reqwest::{Method, Request};
use reqwest_eventsource::Event as SseEvent;
use serde_json::json;

use crate::app::{App, Environment};
use crate::config::{AgentConfig, Config};
use crate::interface::InterfaceId;
use crate::model::Model;
use crate::provider::Provider;
use crate::query::DataQuery;
use crate::request::RequestError;
use crate::request::RequestErrorKind;
use crate::request::test_client::ResponseData;
use crate::testing::{QueueStream, normalize, normalize_json};

fn create_message_event(data: &str) -> SseEvent {
    SseEvent::Message(eventsource_stream::Event {
        event: "message".to_string(),
        data: data.to_string(),
        id: "".to_string(),
        retry: None,
    })
}

fn request_body_value(req: &Request) -> serde_json::Value {
    let bytes = req.body().and_then(|b| b.as_bytes()).unwrap_or(&[]);
    serde_json::from_slice(bytes).unwrap()
}

#[tokio::test]
async fn test_app_prompt_agent() {
    use crate::item::{DbItem, Item, ItemContent};
    use crate::session::{Response, Turn, TurnType};

    let mut app = App::new().unwrap();

    let provider = Provider::create(
        app.conn(),
        "test",
        InterfaceId::Openai,
        "sk-test",
        Some("https://example.test/v1"),
    )
    .unwrap();
    let model = Model::create(app.conn(), provider.id, "gpt-4").unwrap();
    app.switch_model(provider.clone(), model).unwrap();

    let url = "https://example.test/v1/responses";
    let events: Vec<Result<SseEvent, RequestError>> = vec![
        Ok(SseEvent::Open),
        Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
        Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
        Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"Hello there, "}"#)),
        Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"how can I help?"}"#)),
        Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"msg_1","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"Hello there, how can I help?"}]}}"#)),
        Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-1","status":"completed","usage":{"input_tokens":12,"output_tokens":18,"total_tokens":30,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":7}}}}"#)),
        Ok(create_message_event("[DONE]")),
    ];
    app.client_mut()
        .add_response(url, ResponseData::Sse(QueueStream::from(events)));

    // Drive the terminal to input a prompt and submit it.
    for c in "hello".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c)))).await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;

    // Await the spawned agent, then fold its events into the UI.
    app.await_task().await;
    app.process_pending_events().await;

    // The agent should have made a single inference request.
    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method(), Method::POST);
    assert_eq!(requests[0].url().as_str(), url);
    let body = request_body_value(&requests[0]);
    assert_eq!(body["model"], "gpt-4");
    assert_eq!(body["stream"], true);
    assert_eq!(body["input"][1]["role"], "user");
    assert_eq!(body["input"][1]["content"], "hello");

    // The prompt should be recorded in the app state.
    assert_eq!(
        app.query("/command_history").unwrap(),
        json!(["hello"])
    );

    // The model response (distinct from the prompt) should appear in the chat
    // history alongside the prompt. The initial help message is also present.
    let history: Vec<String> = app
        .query("/chat/stacked/inner/history/history/items")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["content"]["value"].as_str().unwrap().to_owned())
        .collect();
    assert!(history.iter().any(|c| c == "hello"));
    assert_eq!(
        history.last().map(String::as_str),
        Some("Hello there, how can I help?")
    );

    // The prompt and the response should both be persisted in the database.
    // Session was created
    assert_eq!(app.query("/session/name").unwrap(), json!("hello"));
    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;

    let turns = Turn::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(
        turns.len(),
        2,
        "expected one user turn and one assistant turn"
    );
    assert_eq!(turns[0].ty().unwrap(), TurnType::User);
    assert_eq!(turns[0].provider_id, None);
    assert_eq!(turns[0].provider_name, None);
    assert_eq!(turns[0].model_id, None);
    let assistant_turn = &turns[1];
    assert_eq!(assistant_turn.ty().unwrap(), TurnType::Assistant);
    assert_eq!(assistant_turn.provider_id, Some(provider.id));
    assert_eq!(assistant_turn.provider_name.as_deref(), Some("test"));
    assert_eq!(assistant_turn.model_id.as_deref(), Some("gpt-4"));

    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(
        items.len(),
        2,
        "expected one user item and one response item"
    );

    assert_eq!(items[0].content, ItemContent::UserText("hello".to_owned()));
    assert_eq!(items[0].turn_id, turns[0].id);
    assert_eq!(items[0].response_id, None);

    let response_item = &items[1];
    assert_eq!(response_item.turn_id, assistant_turn.id);
    assert_eq!(response_item.upstream_id.as_deref(), Some("msg_1"));
    assert_eq!(
        response_item.content,
        ItemContent::ResponseText("Hello there, how can I help?".to_owned())
    );

    let rows = DbItem::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(rows[1].upstream_type.as_deref(), Some("message"));
    assert!(rows[1].raw_data.is_some());

    let responses = Response::list_by_turn(app.conn(), assistant_turn.id).unwrap();
    assert_eq!(responses.len(), 1);
    let response = &responses[0];
    assert_eq!(response.session_id, session_id);
    assert_eq!(response.upstream_id.as_deref(), Some("resp-1"));
    assert_eq!(response.upstream_status.as_deref(), Some("completed"));
    assert_eq!(response.input_tokens, Some(12));
    assert_eq!(response.cached_input_tokens, Some(4));
    assert_eq!(response.output_tokens, Some(18));
    assert_eq!(response.reasoning_tokens, Some(7));
    assert_eq!(response.total_tokens, Some(30));
    assert_eq!(response.raw_request, None);
    assert!(response.raw_response.is_some());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(response.raw_response.as_ref().unwrap())
            .unwrap()["status"],
        "completed"
    );
}

#[tokio::test]
async fn test_system_prompt() {
    let mut app = App::new().unwrap();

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

    let agents_md = app.cwd().path().join("AGENTS.md");
    std::fs::write(&agents_md, "Always answer in lowercase.\n").unwrap();

    let url = "https://example.test/v1/responses";
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"hello."}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-1","status":"completed"}}"#)),
            Ok(create_message_event("[DONE]")),
        ])),
    );

    for c in "hello".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c))))
            .await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url().as_str(), url);
    let body = request_body_value(&requests[0]);
    let canonical = std::fs::canonicalize(&agents_md).unwrap();
    let _session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    assert_eq!(
        body["input"],
        json!([
            {
                "type": "message",
                "role": "system",
                "content": format!(
                    "\
                        Harness: nagaicode/{}\n\
                        \n\
                        Instructions from {}:\n\
                        Always answer in lowercase.\n\
                    ",
                    crate::VERSION,
                    canonical.display(),
                ),
            },
            {"type": "message", "role": "user", "content": "hello"},
        ])
    );
}

#[tokio::test]
async fn test_agent_stream_error() {
    use crate::item::{Item, ItemContent};
    use crate::session::{Response, Turn, TurnType};

    let mut app = App::new().unwrap();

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

    let url = "https://example.test/v1/responses";

    // The stream fails mid-response after some output has been emitted.
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"Hello"}"#)),
            Err(RequestError::new(RequestErrorKind::Other)
                .with_source(std::io::Error::other("network error"))),
        ])),
    );

    for c in "hello".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c))))
            .await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    // The error should be reported in the chat history.
    let history = app
        .query("/chat/stacked/inner/history/history/items")
        .unwrap();
    let history = history.as_array().unwrap();
    let last = history.last().unwrap();
    assert_eq!(last["content"]["type"], json!("error"));
    assert_eq!(last["content"]["value"], json!("network error"));

    // The partial output should be persisted and the response marked failed.
    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;

    let turns = Turn::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].ty().unwrap(), TurnType::User);
    assert_eq!(turns[1].ty().unwrap(), TurnType::Assistant);

    let responses = Response::list_by_turn(app.conn(), turns[1].id).unwrap();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0].upstream_status.as_deref(), Some("failed"));

    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].content, ItemContent::UserText("hello".to_owned()));
    assert_eq!(items[1].content, ItemContent::ResponseText("Hello".to_owned()));
}

#[tokio::test]
async fn test_agent_out_of_order_items() {
    use crate::item::{Item, ItemContent, ReasoningContent};

    let mut app = App::new().unwrap();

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

    let url = "https://example.test/v1/responses";

    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":1,"delta":"The answer is 2."}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":1,"item":{"id":"msg_1","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"The answer is 2."}]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.reasoning_text.delta","item_id":"rs_1","output_index":0,"delta":"I should add."}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-1","status":"completed"}}"#)),
            Ok(create_message_event("[DONE]")),
        ])),
    );

    for c in "what is 1+1?".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c))))
            .await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].content, ItemContent::UserText("what is 1+1?".to_owned()));

    let reasoning = &items[1];
    assert_eq!(reasoning.upstream_id.as_deref(), Some("rs_1"));
    assert_eq!(reasoning.content, ItemContent::Reasoning(ReasoningContent {
        text: Some("I should add.".to_owned()),
        summary: None,
        encrypted: None,
    }));

    let answer = &items[2];
    assert_eq!(answer.upstream_id.as_deref(), Some("msg_1"));
    assert_eq!(answer.content, ItemContent::ResponseText("The answer is 2.".to_owned()));

    assert!(
        answer.id < reasoning.id,
        "expected items inserted in arrival order"
    );
    assert_eq!(
        reasoning.seqno,
        items[0].seqno + 1,
        "expected seqno to follow output_index, not arrival order"
    );
    assert_eq!(answer.seqno, reasoning.seqno + 1);
}

#[tokio::test]
async fn test_agent_history() {
    use crate::item::{DbItem, Item, ItemContent, ReasoningContent};
    use crate::session::{Turn, TurnType};

    let mut app = App::new().unwrap();

    let provider = Provider::create(
        app.conn(),
        "test",
        InterfaceId::Openai,
        "sk-test",
        Some("https://example.test/v1"),
    ).unwrap();
    let model = Model::create(app.conn(), provider.id, "gpt-4").unwrap();
    app.switch_model(provider, model).unwrap();

    let url = "https://example.test/v1/responses";

    // First turn: the model streams a reasoning item followed by its answer.
    // Both are persisted to the session as separate items.
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.reasoning_text.delta","item_id":"rs_1","output_index":0,"delta":"I should add."}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":1,"delta":"The answer is 2."}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":1,"item":{"id":"msg_1","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"The answer is 2."}]}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-1","status":"completed"}}"#)),
            Ok(create_message_event("[DONE]")),
        ])),
    );

    for c in "what is 1+1?".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c))))
            .await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    // The first assistant turn should have recorded one reasoning item and
    // one response item, in that order, after the user prompt item.
    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].content, ItemContent::UserText("what is 1+1?".to_owned()));
    assert_eq!(items[1].upstream_id.as_deref(), Some("rs_1"));
    assert_eq!(items[1].content, ItemContent::Reasoning(ReasoningContent {
        text: Some("I should add.".to_owned()),
        summary: None,
        encrypted: None,
    }));
    assert_eq!(items[2].content, ItemContent::ResponseText("The answer is 2.".to_owned()));

    let rows = DbItem::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(rows[1].upstream_type.as_deref(), Some("reasoning"));

    let turns = Turn::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].ty().unwrap(), TurnType::User);
    assert_eq!(turns[1].ty().unwrap(), TurnType::Assistant);

    // Second turn: the request must include the full conversation history,
    // with reasoning folded in where the interface supports it.
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-2","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_2","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_2","output_index":0,"delta":"You're welcome!"}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"msg_2","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"You're welcome!"}]}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-2","status":"completed"}}"#)),
            Ok(create_message_event("[DONE]")),
        ])),
    );

    for c in "thanks!".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c))))
            .await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 2);
    let body = request_body_value(&requests[1]);
    assert_eq!(
        body["input"],
        json!([
            body["input"][0],
            {"type": "message", "role": "user", "content": "what is 1+1?"},
            {"type": "reasoning", "id": "rs_1", "content": [{"type": "reasoning_text", "text": "I should add."}]},
            {"type": "message", "role": "assistant", "content": "The answer is 2."},
            {"type": "message", "role": "user", "content": "thanks!"}
        ])
    );
}

#[tokio::test]
async fn test_agent_encrypted_reasoning() {
    use crate::item::{Item, ItemContent, ReasoningContent};

    let mut app = App::new().unwrap();

    let provider = Provider::create(
        app.conn(),
        "test",
        InterfaceId::Openai,
        "sk-test",
        Some("https://example.test/v1"),
    ).unwrap();
    let model = Model::create(app.conn(), provider.id, "gpt-4").unwrap();
    app.switch_model(provider, model).unwrap();

    let url = "https://example.test/v1/responses";

    // First turn: the encrypted content only appears on the completed item,
    // not on the added one.
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.reasoning_text.delta","item_id":"rs_1","output_index":0,"delta":"I should add."}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[],"encrypted_content":"encrypted-blob"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":1,"delta":"The answer is 2."}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":1,"item":{"id":"msg_1","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"The answer is 2."}]}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-1","status":"completed"}}"#)),
            Ok(create_message_event("[DONE]")),
        ])),
    );

    for c in "what is 1+1?".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c))))
            .await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[1].content, ItemContent::Reasoning(ReasoningContent {
        text: Some("I should add.".to_owned()),
        summary: None,
        encrypted: Some("encrypted-blob".to_owned()),
    }));

    // Second turn: the reasoning item is replayed with its encrypted content.
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-2","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_2","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_2","output_index":0,"delta":"You're welcome!"}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"msg_2","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"You're welcome!"}]}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-2","status":"completed"}}"#)),
            Ok(create_message_event("[DONE]")),
        ])),
    );

    for c in "thanks!".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c))))
            .await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 2);
    let body = request_body_value(&requests[1]);
    assert_eq!(
        body["input"],
        json!([
            body["input"][0],
            {"type": "message", "role": "user", "content": "what is 1+1?"},
            {
                "type": "reasoning",
                "id": "rs_1",
                "content": [{"type": "reasoning_text", "text": "I should add."}],
                "encrypted_content": "encrypted-blob",
            },
            {"type": "message", "role": "assistant", "content": "The answer is 2."},
            {"type": "message", "role": "user", "content": "thanks!"}
        ])
    );
}

#[tokio::test]
async fn test_agent_tool_call_loop() {
    use crate::item::{Item, ItemContent};
    use crate::session::{Response, Turn, TurnType};

    let mut app = App::new().unwrap();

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

    let url = "https://example.test/v1/responses";

    // First response: the model requests a tool call. The arguments stream in
    // as deltas and are only persisted once the item is done.
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","status":"in_progress","name":"sh","call_id":"call_1","arguments":""}}"#)),
            Ok(create_message_event(r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":0,"delta":"{\"command\": \"echo"}"#)),
            Ok(create_message_event(r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":0,"delta":" 3\"}"}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"fc_1","type":"function_call","status":"completed","name":"sh","call_id":"call_1","arguments":"{\"command\": \"echo 3\"}"}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-1","status":"completed"}}"#)),
        ])),
    );

    // Second response: the model consumes the tool output and answers.
    app.client_mut().add_response(
        url,
        ResponseData::Sse(QueueStream::from(vec![
            Ok(SseEvent::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-2","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_2","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_2","output_index":0,"delta":"The answer is 3."}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"msg_2","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"The answer is 3."}]}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-2","status":"completed"}}"#)),
        ])),
    );

    for c in "call the sh tool".chars() {
        app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c)))).await;
    }
    app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
    app.await_task().await;
    app.process_pending_events().await;

    // The agent should have made two inference requests within a single turn.
    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url().as_str(), url);
    assert_eq!(requests[1].url().as_str(), url);

    // The second request replays the tool call and its output.
    let body = request_body_value(&requests[1]);
    assert_eq!(
        normalize_json(&body["input"]),
        json!([
            body["input"][0],
            {"type": "message", "role": "user", "content": "call the sh tool"},
            {
                "type": "function_call",
                "call_id": "call_1",
                "name": "sh",
                "arguments": r#"{"command":"echo 3"}"#,
            },
            {
                "type": "function_call_output",
                "call_id": "call_1",
                "output": [
                    {"type": "input_text", "text": "stdout:\n3\n"},
                    {"type": "input_text", "text": "return code: 0"},
                ],
            },
        ])
    );

    // Both responses live in one assistant turn.
    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let turns = Turn::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].ty().unwrap(), TurnType::User);
    assert_eq!(turns[1].ty().unwrap(), TurnType::Assistant);

    let responses = Response::list_by_turn(app.conn(), turns[1].id).unwrap();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0].upstream_id.as_deref(), Some("resp-1"));
    assert_eq!(responses[0].upstream_status.as_deref(), Some("completed"));
    assert_eq!(responses[1].upstream_id.as_deref(), Some("resp-2"));
    assert_eq!(responses[1].upstream_status.as_deref(), Some("completed"));

    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].content, ItemContent::UserText("call the sh tool".to_owned()));
    assert_eq!(items[1].upstream_id.as_deref(), Some("fc_1"));
    // Tool args and output survive the round trip through the database.
    assert_eq!(
        normalize_json(&items[1].query("/content").unwrap()),
        json!({
            "type": "tool_call",
            "tool_name": "sh",
            "call_id": "call_1",
            "args": { "command": "echo 3" },
            "completion": {
                "renderer": "sh",
                "output": {
                    "status": "completed",
                    "content": { "stdout": "3\n", "stderr": "", "return_code": 0 },
                },
            },
        })
    );
    // Completing a tool call also records a separate tool output item.
    assert_eq!(items[2].upstream_id.as_deref(), Some("fc_1"));
    assert_eq!(
        normalize_json(&items[2].query("/content").unwrap()),
        json!({
            "type": "tool_output",
            "tool_name": "sh",
            "call_id": "call_1",
            "args": { "command": "echo 3" },
            "completion": {
                "renderer": "sh",
                "output": {
                    "status": "completed",
                    "content": { "stdout": "3\n", "stderr": "", "return_code": 0 },
                },
            },
        })
    );
    assert_eq!(items[3].upstream_id.as_deref(), Some("msg_2"));
    assert_eq!(items[3].content, ItemContent::ResponseText("The answer is 3.".to_owned()));
}

#[tokio::test]
async fn test_agent_parallel_tool_calls() {
    use crate::item::{Item, ItemContent, ToolOutput};

    let url = "https://example.test/v1/responses";

    for parallel in [false, true] {
        let mut env = Environment::new().unwrap();
        env.write_config(&Config {
            agent: AgentConfig {
                parallel_tool_calls: parallel,
                ..Default::default()
            },
            ..Default::default()
        }).unwrap();
        let mut app = App::with_environment(env).unwrap();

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

        // First response: the model requests two tool calls at once.
        app.client_mut().add_response(
            url,
            ResponseData::Sse(QueueStream::from(vec![
                Ok(SseEvent::Open),
                Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-1","status":"in_progress"}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","status":"in_progress","name":"sh","call_id":"call_1","arguments":""}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"fc_1","type":"function_call","status":"completed","name":"sh","call_id":"call_1","arguments":"{\"command\": \"echo a\"}"}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"fc_2","type":"function_call","status":"in_progress","name":"sh","call_id":"call_2","arguments":""}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":1,"item":{"id":"fc_2","type":"function_call","status":"completed","name":"sh","call_id":"call_2","arguments":"{\"command\": \"echo b\"}"}}"#)),
                Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-1","status":"completed"}}"#)),
                Ok(create_message_event("[DONE]")),
            ])),
        );

        // Second response: the model consumes both outputs and answers.
        app.client_mut().add_response(
            url,
            ResponseData::Sse(QueueStream::from(vec![
                Ok(SseEvent::Open),
                Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-2","status":"in_progress"}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_2","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_2","output_index":0,"delta":"Done."}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"msg_2","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}"#)),
                Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-2","status":"completed"}}"#)),
                Ok(create_message_event("[DONE]")),
            ])),
        );

        for c in "call two tools".chars() {
            app.handle_input(Event::Key(KeyEvent::from(KeyCode::Char(c)))).await;
        }
        app.handle_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT))).await;
        app.await_task().await;
        app.process_pending_events().await;

        // Both tool calls completed before the next inference request.
        let requests = app.client_mut().get_requests();
        assert_eq!(requests.len(), 2, "parallel = {parallel}");
        let body = request_body_value(&requests[1]);
        let input = body["input"].as_array().unwrap();
        for call_id in ["call_1", "call_2"] {
            assert!(
                input.iter().any(|item|
                    item["type"] == json!("function_call_output")
                        && item["call_id"] == json!(call_id)
                ),
                "missing output for '{call_id}' (parallel = {parallel})",
            );
        }

        let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
        let items = Item::list_by_session(app.conn(), session_id).unwrap();

        let mut outputs = Vec::new();
        for item in &items {
            let Some(call) = item.content.as_tool_call() else { continue };
            let completion = call.completion.clone().unwrap();
            let ToolOutput::Completed { value } = completion.output else {
                panic!("tool call '{}' failed (parallel = {parallel})", call.call_id);
            };
            let stdout = normalize(value["stdout"].as_str().unwrap());
            outputs.push((call.call_id.clone(), stdout));
        }
        outputs.sort();
        assert_eq!(
            outputs,
            vec![
                ("call_1".to_owned(), "a\n".to_owned()),
                ("call_2".to_owned(), "b\n".to_owned()),
            ],
            "parallel = {parallel}",
        );

        let tool_outputs = items
            .iter()
            .filter(|item| item.content.as_tool_output().is_some())
            .count();
        assert_eq!(tool_outputs, 2, "parallel = {parallel}");
        assert!(
            items.iter().any(|item| matches!(&item.content,
                ItemContent::ResponseText(text) if text == "Done."
            )),
            "parallel = {parallel}",
        );
    }
}
