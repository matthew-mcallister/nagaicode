use reqwest::{Method, Request};
use reqwest_eventsource::Event as SseEvent;
use serde_json::{Value, json};

use crate::app::{App, Environment};
use crate::config::{AgentConfig, Config};
use crate::interface::Usage;
use crate::query::DataQuery;
use crate::request::RequestError;
use crate::request::RequestErrorKind;
use crate::request::test_client::ResponseData;
use crate::system_prompt::SUBAGENT_PROMPT;
use crate::testing::{
    QueueStream, normalize, normalize_json, submit_await, init_app,
};

const URL: &str = "https://example.test/v1/responses";

fn create_message_event(data: &str) -> SseEvent {
    SseEvent::Message(eventsource_stream::Event {
        event: "message".to_string(),
        data: data.to_string(),
        id: "".to_string(),
        retry: None,
    })
}

fn message(value: Value) -> SseEvent {
    create_message_event(&value.to_string())
}

fn text(text: impl Into<String>) -> Output {
    Output::Text(text.into())
}

fn reasoning(text: impl Into<String>) -> Output {
    Output::Reasoning(text.into())
}

fn encrypted_reasoning(
    text: impl Into<String>,
    encrypted: impl Into<String>,
) -> Output {
    Output::EncryptedReasoning {
        text: text.into(),
        encrypted: encrypted.into(),
    }
}

fn tool_call(name: impl Into<String>, args: Value) -> Output {
    Output::ToolCall(name.into(), args)
}

fn error(source: impl Into<String>) -> Output {
    Output::Error(source.into())
}

fn raw(data: &'static str) -> Output {
    Output::Raw(data)
}

enum Output {
    Text(String),
    Reasoning(String),
    EncryptedReasoning { text: String, encrypted: String },
    ToolCall(String, Value),
    Error(String),
    Raw(&'static str),
}

#[derive(Default)]
struct MockResponse<'a> {
    outputs: &'a [Output],
    usage: Option<Usage>,
}

impl<'a> MockResponse<'a> {
    fn new(outputs: &'a [Output]) -> Self {
        Self {
            outputs,
            ..Default::default()
        }
    }
}

struct Fixture {
    n: usize,
}

impl Fixture {
    fn new() -> Self {
        Self { n: 0 }
    }

    fn add_response(&mut self, app: &mut App, response: MockResponse) {
        let response_id = format!("resp-{}", self.next());
        let mut events = vec![
            Ok(SseEvent::Open),
            Ok(message(json!({
                "type": "response.created",
                "response": {"id": response_id, "status": "in_progress"},
            }))),
        ];
        for (output_index, output) in response.outputs.iter().enumerate() {
            events.extend(self.events(output_index, output));
        }
        let mut completed = json!({
            "type": "response.completed",
            "response": {"id": response_id, "status": "completed"},
        });
        if let Some(usage) = &response.usage {
            completed["response"]["usage"] = json!({
                "input_tokens": usage.input_tokens,
                "output_tokens": usage.output_tokens,
                "total_tokens": usage.total_tokens,
                "input_tokens_details": {
                    "cached_tokens": usage.cached_input_tokens,
                },
                "output_tokens_details": {
                    "reasoning_tokens": usage.reasoning_tokens,
                },
            });
        }
        events.push(Ok(message(completed)));
        events.push(Ok(create_message_event("[DONE]")));
        app.client_mut()
            .add_response(URL, ResponseData::Sse(QueueStream::from(events)));
    }

    fn next(&mut self) -> usize {
        self.n += 1;
        self.n
    }

    fn events(
        &mut self,
        output_index: usize,
        output: &Output,
    ) -> Vec<Result<SseEvent, RequestError>> {
        match output {
            Output::Text(text) => {
                let id = format!("msg_{}", self.next());
                vec![
                    Ok(self.item_added(output_index, json!({
                        "id": id,
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": [],
                    }))),
                    Ok(message(json!({
                        "type": "response.output_text.delta",
                        "item_id": id,
                        "output_index": output_index,
                        "delta": text,
                    }))),
                    Ok(self.item_done(output_index, json!({
                        "id": id,
                        "type": "message",
                        "status": "completed",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}],
                    }))),
                ]
            }
            Output::Reasoning(text) => self.reasoning(output_index, text, None),
            Output::EncryptedReasoning { text, encrypted } => {
                self.reasoning(output_index, text, Some(encrypted))
            }
            Output::ToolCall(name, args) => {
                let n = self.next();
                let id = format!("fc_{n}");
                let call_id = format!("call_{n}");
                let arguments = args.to_string();
                vec![
                    Ok(self.item_added(output_index, json!({
                        "id": id,
                        "type": "function_call",
                        "status": "in_progress",
                        "name": name,
                        "call_id": call_id,
                        "arguments": "",
                    }))),
                    Ok(message(json!({
                        "type": "response.function_call_arguments.delta",
                        "item_id": id,
                        "output_index": output_index,
                        "delta": arguments,
                    }))),
                    Ok(self.item_done(output_index, json!({
                        "id": id,
                        "type": "function_call",
                        "status": "completed",
                        "name": name,
                        "call_id": call_id,
                        "arguments": arguments,
                    }))),
                ]
            }
            Output::Error(source) => vec![Err(RequestError::new(
                RequestErrorKind::Other,
            ).with_source(std::io::Error::other(source.to_owned())))],
            Output::Raw(data) => vec![Ok(create_message_event(data))],
        }
    }

    fn reasoning(
        &mut self,
        output_index: usize,
        text: &str,
        encrypted: Option<&str>,
    ) -> Vec<Result<SseEvent, RequestError>> {
        let id = format!("rs_{}", self.next());
        let mut item = json!({"id": id, "type": "reasoning", "summary": []});
        if let Some(encrypted) = encrypted {
            item["encrypted_content"] = json!(encrypted);
        }
        vec![
            Ok(self.item_added(output_index, json!({
                "id": id,
                "type": "reasoning",
                "summary": [],
            }))),
            Ok(message(json!({
                "type": "response.reasoning_text.delta",
                "item_id": id,
                "output_index": output_index,
                "delta": text,
            }))),
            Ok(self.item_done(output_index, item)),
        ]
    }

    fn item_added(&self, output_index: usize, item: Value) -> SseEvent {
        message(json!({
            "type": "response.output_item.added",
            "output_index": output_index,
            "item": item,
        }))
    }

    fn item_done(&self, output_index: usize, item: Value) -> SseEvent {
        message(json!({
            "type": "response.output_item.done",
            "output_index": output_index,
            "item": item,
        }))
    }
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

    init_app(&mut app);
    let provider_id = app.selected_model().unwrap().0.id;

    let mut fixture = Fixture::new();
    fixture.add_response(&mut app, MockResponse {
        outputs: &[
            raw(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#),
            raw(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"Hello there, "}"#),
            raw(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"how can I help?"}"#),
            raw(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"msg_1","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"Hello there, how can I help?"}]}}"#),
        ],
        usage: Some(Usage {
            input_tokens: 12,
            cached_input_tokens: 4,
            output_tokens: 18,
            reasoning_tokens: 7,
            total_tokens: 30,
        }),
    });

    // Drive the terminal to input a prompt and submit it.
    submit_await(&mut app, "hello").await;

    // The agent should have made a single inference request.
    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method(), Method::POST);
    assert_eq!(requests[0].url().as_str(), URL);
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
    assert_eq!(assistant_turn.provider_id, Some(provider_id));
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

    init_app(&mut app);

    let cwd = app.cwd().path().to_path_buf();
    let agents_md = cwd.join("AGENTS.md");
    std::fs::write(&agents_md, "Always answer in lowercase.\n").unwrap();

    let mut fixture = Fixture::new();
    fixture.add_response(&mut app, MockResponse {
        outputs: &[text("hello.")],
        ..Default::default()
    });

    submit_await(&mut app, "hello").await;

    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url().as_str(), URL);
    let body = request_body_value(&requests[0]);
    let canonical = std::fs::canonicalize(&agents_md).unwrap();
    let _session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    assert_eq!(body["input"], json!([
        {
            "type": "message",
            "role": "system",
            "content": format!(
                "\
                    Harness: nagaicode/{}\n\
                    Current working directory: {}\n\
                    \n\
                    Instructions from {}:\n\
                    Always answer in lowercase.\n\
                ",
                crate::VERSION,
                cwd.display(),
                canonical.display(),
            ),
        },
        {"type": "message", "role": "user", "content": "hello"},
    ]));
}

#[tokio::test]
async fn test_agent_stream_error() {
    use crate::item::{Item, ItemContent};
    use crate::session::{Response, Turn, TurnType};

    let mut app = App::new().unwrap();

    init_app(&mut app);

    // The stream fails mid-response after some output has been emitted.
    let mut fixture = Fixture::new();
    fixture.add_response(&mut app, MockResponse {
        outputs: &[
            text("Hello"),
            error("network error"),
        ],
        ..Default::default()
    });

    submit_await(&mut app, "hello").await;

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

    init_app(&mut app);

    app.client_mut().add_response(
        URL,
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

    submit_await(&mut app, "what is 1+1?").await;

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

    init_app(&mut app);

    // First turn: the model streams a reasoning item followed by its answer.
    // Both are persisted to the session as separate items.
    let mut fixture = Fixture::new();
    fixture.add_response(&mut app, MockResponse {
        outputs: &[
            reasoning("I should add."),
            text("The answer is 2."),
        ],
        ..Default::default()
    });

    submit_await(&mut app, "what is 1+1?").await;

    // The first assistant turn should have recorded one reasoning item and
    // one response item, in that order, after the user prompt item.
    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].content, ItemContent::UserText("what is 1+1?".to_owned()));
    assert_eq!(items[1].upstream_id.as_deref(), Some("rs_2"));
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
    fixture.add_response(&mut app, MockResponse {
        outputs: &[text("You're welcome!")],
        ..Default::default()
    });

    submit_await(&mut app, "thanks!").await;

    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 2);
    let body = request_body_value(&requests[1]);
    assert_eq!(
        body["input"],
        json!([
            body["input"][0],
            {"type": "message", "role": "user", "content": "what is 1+1?"},
            {"type": "reasoning", "id": "rs_2", "content": [{"type": "reasoning_text", "text": "I should add."}]},
            {"type": "message", "role": "assistant", "content": "The answer is 2."},
            {"type": "message", "role": "user", "content": "thanks!"}
        ])
    );
}

#[tokio::test]
async fn test_agent_encrypted_reasoning() {
    use crate::item::{Item, ItemContent, ReasoningContent};

    let mut app = App::new().unwrap();

    init_app(&mut app);

    // First turn: the encrypted content only appears on the completed item,
    // not on the added one.
    let mut fixture = Fixture::new();
    fixture.add_response(&mut app, MockResponse {
        outputs: &[
            encrypted_reasoning("I should add.", "encrypted-blob"),
            text("The answer is 2."),
        ],
        ..Default::default()
    });

    submit_await(&mut app, "what is 1+1?").await;

    let session_id = app.query("/session/id").unwrap().as_i64().unwrap() as i32;
    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[1].content, ItemContent::Reasoning(ReasoningContent {
        text: Some("I should add.".to_owned()),
        summary: None,
        encrypted: Some("encrypted-blob".to_owned()),
    }));

    // Second turn: the reasoning item is replayed with its encrypted content.
    fixture.add_response(&mut app, MockResponse {
        outputs: &[text("You're welcome!")],
        ..Default::default()
    });

    submit_await(&mut app, "thanks!").await;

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
                "id": "rs_2",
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

    init_app(&mut app);

    // First response: the model requests a tool call. The arguments stream in
    // as deltas and are only persisted once the item is done.
    let mut fixture = Fixture::new();
    fixture.add_response(&mut app, MockResponse {
        outputs: &[tool_call("sh", json!({"command": "echo 3"}))],
        ..Default::default()
    });

    // Second response: the model consumes the tool output and answers.
    fixture.add_response(&mut app, MockResponse {
        outputs: &[text("The answer is 3.")],
        ..Default::default()
    });

    submit_await(&mut app, "call the sh tool").await;

    // The agent should have made two inference requests within a single turn.
    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url().as_str(), URL);
    assert_eq!(requests[1].url().as_str(), URL);

    // The second request replays the tool call and its output.
    let body = request_body_value(&requests[1]);
    assert_eq!(
        normalize_json(&body["input"]),
        json!([
            body["input"][0],
            {"type": "message", "role": "user", "content": "call the sh tool"},
            {
                "type": "function_call",
                "call_id": "call_2",
                "name": "sh",
                "arguments": r#"{"command":"echo 3"}"#,
            },
            {
                "type": "function_call_output",
                "call_id": "call_2",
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
    assert_eq!(responses[1].upstream_id.as_deref(), Some("resp-3"));
    assert_eq!(responses[1].upstream_status.as_deref(), Some("completed"));

    let items = Item::list_by_session(app.conn(), session_id).unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].content, ItemContent::UserText("call the sh tool".to_owned()));
    assert_eq!(items[1].upstream_id.as_deref(), Some("fc_2"));
    // Tool args and output survive the round trip through the database.
    assert_eq!(
        normalize_json(&items[1].query("/content").unwrap()),
        json!({
            "type": "tool_call",
            "tool_name": "sh",
            "call_id": "call_2",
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
    assert_eq!(items[2].upstream_id.as_deref(), Some("fc_2"));
    assert_eq!(
        normalize_json(&items[2].query("/content").unwrap()),
        json!({
            "type": "tool_output",
            "tool_name": "sh",
            "call_id": "call_2",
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
    assert_eq!(items[3].upstream_id.as_deref(), Some("msg_4"));
    assert_eq!(items[3].content, ItemContent::ResponseText("The answer is 3.".to_owned()));
}

#[tokio::test]
async fn test_agent_parallel_tool_calls() {
    use crate::item::{Item, ItemContent, ToolOutput};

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

        init_app(&mut app);

        // First response: the model requests two tool calls at once.
        let mut fixture = Fixture::new();
        fixture.add_response(&mut app, MockResponse {
            outputs: &[
                tool_call("sh", json!({"command": "echo a"})),
                tool_call("sh", json!({"command": "echo b"})),
            ],
            ..Default::default()
        });

        // Second response: the model consumes both outputs and answers.
        fixture.add_response(&mut app, MockResponse {
            outputs: &[text("Done.")],
            ..Default::default()
        });

        submit_await(&mut app, "call two tools").await;

        // Both tool calls completed before the next inference request.
        let requests = app.client_mut().get_requests();
        assert_eq!(requests.len(), 2, "parallel = {parallel}");
        let body = request_body_value(&requests[1]);
        let input = body["input"].as_array().unwrap();
        for call_id in ["call_2", "call_3"] {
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
                ("call_2".to_owned(), "a\n".to_owned()),
                ("call_3".to_owned(), "b\n".to_owned()),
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

#[tokio::test]
async fn test_subagent() {
    let mut app = App::new().unwrap();
    init_app(&mut app);

    let prompt = "What is 2 + 2?";
    let mut fixture = Fixture::new();
    fixture.add_response(&mut app, MockResponse::new(&[
        reasoning("Gonna need some help for this one."),
        text("Let me delegate."),
        tool_call("query_subagent", json!({"prompt": "What is 2 + 2?"}))
    ]));
    fixture.add_response(&mut app, MockResponse::new(&[
        text("2 + 2 = 4"),
    ]));
    fixture.add_response(&mut app, MockResponse::new(&[
        reasoning("He's wrong."),
        text("2 + 2 = 5"),
    ]));

    submit_await(&mut app, prompt).await;

    let requests = app.client_mut().get_requests();
    assert_eq!(requests.len(), 3);

    // Check system prompt of subagent
    let cwd = app.cwd().path().to_path_buf();
    let body = request_body_value(&requests[1]);
    assert_eq!(body["input"], json!([
        {
            "type": "message",
            "role": "system",
            "content": format!(
                "Harness: nagaicode/{}\n\
                Current working directory: {}\n\
                \n\
                {SUBAGENT_PROMPT}\n",
                crate::VERSION,
                cwd.display(),
            ),
        },
        {"type": "message", "role": "user", "content": "What is 2 + 2?"},
    ]));
}
