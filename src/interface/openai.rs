use futures::{Stream, StreamExt};
use log::{trace, error};
use reqwest_eventsource::{Error as EventSourceError, Event};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AnyError, AnyResult};
use crate::interface::{
    ChatMessage, InferenceEvent, InferenceParams, InterfaceModel, ItemDelta, OutputItemEvent,
    ReasoningEffort, ResponseCompleted, ResponseCreated, ResponseFailed, ToolInfo,
    ToolOutputContent, Usage,
};
use crate::request::DefaultClient;
#[allow(unused_imports)]
use crate::request::{Client as _, Response as _};
use crate::request::RequestError;

/// HTTP client wrapping a [`DefaultClient`] with auth and a base URL.
#[derive(Clone, Debug)]
pub struct Client {
    base_url: String,
    api_key: String,
    inner: DefaultClient,
    builder: reqwest::Client,
}

impl Client {
    pub fn new(base_url: String, api_key: String, inner: DefaultClient) -> Self {
        Self {
            base_url,
            api_key,
            inner,
            builder: reqwest::Client::new(),
        }
    }

    /// Returns the underlying client.
    pub fn inner(&self) -> &DefaultClient {
        &self.inner
    }

    /// Performs an authenticated GET and deserializes the JSON body.
    pub async fn get<T: DeserializeOwned>(&self, endpoint: &str) -> AnyResult<T> {
        let url = format!("{}{}", self.base_url, endpoint);
        let request = self
            .builder
            .get(url.clone())
            .bearer_auth(&self.api_key)
            .build()?;
        trace!("GET {}", request.url());
        let response = self.inner.execute(request).await?;
        let response = response.error_for_status()?;
        let status = response.status();
        let body = response.text().await?;
        trace!("GET {url} -> {status} {body}");
        Ok(serde_json::from_str::<T>(&body)?)
    }

    /// Performs an authenticated POST and returns the SSE event stream.
    pub fn post_sse<T: Serialize>(
        &self,
        endpoint: &str,
        body: &T,
    ) -> AnyResult<impl Stream<Item = Result<Event, RequestError>> + use<'_, T>> {
        let request = self
            .builder
            .post(format!("{}{}", self.base_url, endpoint))
            .bearer_auth(&self.api_key)
            .header("Content-Type", "application/json")
            .json(body)
            .build()?;
        let request_body = request.body().and_then(|b| b.as_bytes()).unwrap_or(&[]);
        trace!(
            "POST {} {}",
            request.url(),
            String::from_utf8(request_body.to_vec())?,
        );
        Ok(self.inner.stream(request))
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum RequestReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl From<ReasoningEffort> for RequestReasoningEffort {
    fn from(effort: ReasoningEffort) -> Self {
        match effort {
            ReasoningEffort::None => Self::None,
            ReasoningEffort::Minimal => Self::Minimal,
            ReasoningEffort::Low => Self::Low,
            ReasoningEffort::Medium => Self::Medium,
            ReasoningEffort::High => Self::High,
            ReasoningEffort::Xhigh => Self::Xhigh,
            ReasoningEffort::Max => Self::Max,
        }
    }
}

#[derive(Debug, Serialize)]
struct RequestReasoning {
    effort: RequestReasoningEffort,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum InputItem<'a> {
    Message {
        #[serde(rename = "type")]
        r#type: &'static str,
        role: &'static str,
        content: &'a str,
    },
    Reasoning {
        #[serde(rename = "type")]
        r#type: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<&'a str>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        content: Vec<ReasoningText<'a>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        encrypted_content: Option<&'a str>,
    },
    FunctionCall {
        #[serde(rename = "type")]
        r#type: &'static str,
        call_id: &'a str,
        name: &'a str,
        #[serde(default)]
        arguments: &'a str,
    },
    FunctionCallOutput {
        #[serde(rename = "type")]
        r#type: &'static str,
        call_id: &'a str,
        output: Vec<RequestOutputContent<'a>>,
    },
}

/// Content part of a tool output, as accepted by the inference API.
#[derive(Debug, Serialize)]
#[serde(tag = "type")]
enum RequestOutputContent<'a> {
    #[serde(rename = "input_text")]
    Text { text: &'a str },
    #[serde(rename = "input_image")]
    Image { image_url: &'a str },
}

impl<'a> From<&'a ToolOutputContent<'a>> for RequestOutputContent<'a> {
    fn from(content: &'a ToolOutputContent<'a>) -> Self {
        match content {
            ToolOutputContent::Text { text } => Self::Text { text },
            ToolOutputContent::Image { url } => Self::Image { image_url: url },
        }
    }
}

#[derive(Debug, Serialize)]
struct ReasoningText<'a> {
    #[serde(rename = "type")]
    r#type: &'static str,
    text: &'a str,
}

#[derive(Debug, Serialize)]
struct RequestToolInfo<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
    strict: bool,
}

impl<'a> From<&'a ToolInfo> for RequestToolInfo<'a> {
    fn from(tool: &'a ToolInfo) -> Self {
        Self {
            name: &tool.name,
            description: &tool.description,
            parameters: &tool.input_schema,
            strict: true,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum RequestTool<'a> {
    Function(RequestToolInfo<'a>),
}

impl<'a> From<&'a ToolInfo> for RequestTool<'a> {
    fn from(tool: &'a ToolInfo) -> Self {
        Self::Function(tool.into())
    }
}

#[derive(Debug, Serialize)]
struct CreateResponseRequest<'a> {
    model: &'a str,
    input: Vec<InputItem<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<RequestReasoning>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<RequestTool<'a>>,
    stream: bool,
}

impl<'a> CreateResponseRequest<'a> {
    fn from_params(params: &'a InferenceParams<'a>) -> Self {
        let input = params
            .input
            .iter()
            .map(|msg| match msg {
                ChatMessage::System { content } => InputItem::Message {
                    r#type: "message",
                    role: "system",
                    content: content.as_ref(),
                },
                ChatMessage::Message { content } => InputItem::Message {
                    r#type: "message",
                    role: "user",
                    content,
                },
                ChatMessage::Response { content } => InputItem::Message {
                    r#type: "message",
                    role: "assistant",
                    content,
                },
                ChatMessage::Reasoning {
                    id,
                    text,
                    encrypted,
                } => InputItem::Reasoning {
                    r#type: "reasoning",
                    id: *id,
                    content: text
                        .map(|text| {
                            vec![ReasoningText {
                                r#type: "reasoning_text",
                                text,
                            }]
                        })
                        .unwrap_or_default(),
                    encrypted_content: *encrypted,
                },
                ChatMessage::ToolCall {
                    call_id,
                    name,
                    arguments,
                } => InputItem::FunctionCall {
                    r#type: "function_call",
                    call_id,
                    name,
                    arguments,
                },
                ChatMessage::ToolOutput {
                    call_id,
                    output,
                } => InputItem::FunctionCallOutput {
                    r#type: "function_call_output",
                    call_id,
                    output: output.iter().map(RequestOutputContent::from).collect(),
                },
            })
            .collect();

        let tools = params.tools.iter().map(RequestTool::from).collect();

        Self {
            model: params.model_id,
            input,
            temperature: Some(params.temperature),
            reasoning: params.reasoning_effort.map(|effort| RequestReasoning {
                effort: effort.into(),
            }),
            tools,
            stream: true,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum ResponseStreamEvent {
    #[serde(rename = "response.created")]
    Created { response: ResponsePayload },
    #[serde(rename = "response.output_item.added")]
    OutputItemAdded {
        #[serde(default)]
        output_index: i64,
        item: OutputItemPayload,
    },
    #[serde(rename = "response.output_item.done")]
    OutputItemDone {
        #[serde(default)]
        output_index: i64,
        item: OutputItemPayload,
    },
    #[serde(rename = "response.output_text.delta")]
    OutputTextDelta {
        #[serde(default)]
        output_index: i64,
        delta: String,
    },
    #[serde(rename = "response.reasoning_text.delta")]
    ReasoningTextDelta {
        #[serde(default)]
        output_index: i64,
        delta: String,
    },
    #[serde(rename = "response.reasoning_summary_text.delta")]
    ReasoningSummaryTextDelta {
        #[serde(default)]
        output_index: i64,
        delta: String,
    },
    #[serde(rename = "response.function_call_arguments.delta")]
    FunctionCallArgsDelta {
        #[serde(default)]
        output_index: i64,
        delta: String,
    },
    #[serde(rename = "response.completed")]
    Completed { response: ResponsePayload },
    #[serde(rename = "response.incomplete")]
    Incomplete { response: ResponsePayload },
    #[serde(rename = "response.failed")]
    Failed { response: ResponsePayload },
    #[serde(rename = "error")]
    Error(ResponseError),
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
struct OutputItemPayload {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "type")]
    ty: String,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponsePayload {
    #[serde(default)]
    id: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    usage: Option<ResponseUsage>,
    #[serde(default)]
    error: Option<ResponseError>,
}

#[derive(Debug, Deserialize, Default)]
struct ResponseUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
    #[serde(default)]
    input_tokens_details: InputTokensDetails,
    #[serde(default)]
    output_tokens_details: OutputTokensDetails,
}

#[derive(Debug, Default, Deserialize)]
struct InputTokensDetails {
    #[serde(default)]
    cached_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
struct OutputTokensDetails {
    #[serde(default)]
    reasoning_tokens: u64,
}

impl From<ResponseUsage> for Usage {
    fn from(value: ResponseUsage) -> Self {
        Self {
            input_tokens: value.input_tokens,
            cached_input_tokens: value.input_tokens_details.cached_tokens,
            output_tokens: value.output_tokens,
            reasoning_tokens: value.output_tokens_details.reasoning_tokens,
            total_tokens: value.total_tokens,
        }
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
struct ResponseError {
    message: String,
    #[allow(dead_code)]
    #[serde(default)]
    code: Option<String>,
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for ResponseError {}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
}

#[derive(Debug)]
pub struct OpenaiInterface {
    client: Client,
}

impl OpenaiInterface {
    pub fn new(base_url: String, api_key: String, client: DefaultClient) -> Self {
        Self {
            client: Client::new(base_url, api_key, client),
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub async fn get_models(&self) -> AnyResult<Vec<InterfaceModel>> {
        let parsed: ModelsResponse = self.client.get("/models").await?;
        Ok(parsed
            .data
            .into_iter()
            .map(|m| InterfaceModel { id: m.id })
            .collect())
    }

    pub fn generate(
        &self,
        params: InferenceParams<'_>,
    ) -> impl Stream<Item = AnyResult<InferenceEvent>> + use<> {
        let req_body = CreateResponseRequest::from_params(&params);
        let req_body = serde_json::to_value(req_body).unwrap();
        let client = self.client.clone();

        async_stream::try_stream! {
            let event_source = client.post_sse("/responses", &req_body)?;
            futures::pin_mut!(event_source);
            while let Some(event_res) = event_source.next().await {
                // Work around lack of logging in reqwest_eventsource by
                // extracting request body here (not AI slop code)
                let res = match event_res {
                    Ok(res) => res,
                    Err(e) => {
                        let kind = e.kind();
                        let e: AnyError = match e.into_source() {
                            Some(source) => match source.downcast::<reqwest_eventsource::Error>() {
                                Ok(source) => match *source {
                                    EventSourceError::InvalidStatusCode(_, response) => {
                                        let status = response.status();
                                        let text = response.text().await.unwrap_or(String::new());
                                        error!("stream error: status {}: {}", status, text);
                                        anyhow::anyhow!("stream error: status {}", status)
                                    }
                                    source => source.into(),
                                },
                                Err(source) => anyhow::Error::from_boxed(source),
                            },
                            None => RequestError::new(kind).into(),
                        };
                        Err(e)?;
                        return;
                    },
                };

                match res {
                    Event::Open => continue,
                    Event::Message(msg) => {
                        let trimmed = msg.data.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed == "[DONE]" {
                            return;
                        }
                        trace!("SSE event {}", trimmed);
                        let raw_event: serde_json::Value = serde_json::from_str(trimmed)?;
                        let event: ResponseStreamEvent =
                            serde_json::from_value(raw_event.clone())?;
                        match event {
                            ResponseStreamEvent::Created { response } => {
                                yield InferenceEvent::Created(ResponseCreated {
                                    id: response.id,
                                    status: response.status
                                        .unwrap_or_else(|| "in_progress".into()),
                                });
                            }
                            ResponseStreamEvent::OutputItemAdded { output_index, item } => {
                                yield InferenceEvent::OutputItemAdded(OutputItemEvent {
                                    output_index,
                                    id: item.id,
                                    ty: item.ty,
                                    call_id: item.call_id,
                                    tool_name: item.name,
                                    tool_args: item.arguments,
                                    raw: raw_event["item"].clone(),
                                });
                            }
                            ResponseStreamEvent::OutputItemDone { output_index, item } => {
                                yield InferenceEvent::OutputItemDone(OutputItemEvent {
                                    output_index,
                                    id: item.id,
                                    ty: item.ty,
                                    call_id: item.call_id,
                                    tool_name: item.name,
                                    tool_args: item.arguments,
                                    raw: raw_event["item"].clone(),
                                });
                            }
                            ResponseStreamEvent::OutputTextDelta { output_index, delta } => {
                                yield InferenceEvent::OutputTextDelta(ItemDelta {
                                    output_index,
                                    delta,
                                });
                            }
                            ResponseStreamEvent::ReasoningTextDelta { output_index, delta } => {
                                yield InferenceEvent::ReasoningTextDelta(ItemDelta {
                                    output_index,
                                    delta,
                                });
                            }
                            ResponseStreamEvent::ReasoningSummaryTextDelta {
                                output_index,
                                delta,
                            } => {
                                yield InferenceEvent::ReasoningSummaryDelta(ItemDelta {
                                    output_index,
                                    delta,
                                });
                            }
                            ResponseStreamEvent::FunctionCallArgsDelta {
                                output_index,
                                delta,
                            } => {
                                yield InferenceEvent::FunctionCallArgsDelta(ItemDelta {
                                    output_index,
                                    delta,
                                });
                            }
                            ResponseStreamEvent::Completed { response } => {
                                yield InferenceEvent::Completed(ResponseCompleted {
                                    status: response
                                        .status
                                        .unwrap_or_else(|| "completed".into()),
                                    usage: response.usage.map(Usage::from),
                                    raw_response: raw_event["response"].clone(),
                                });
                                return;
                            }
                            ResponseStreamEvent::Incomplete { response } => {
                                yield InferenceEvent::Completed(ResponseCompleted {
                                    status: response
                                        .status
                                        .unwrap_or_else(|| "incomplete".into()),
                                    usage: response.usage.map(Usage::from),
                                    raw_response: raw_event["response"].clone(),
                                });
                                return;
                            }
                            ResponseStreamEvent::Failed { response } => {
                                yield InferenceEvent::Failed(ResponseFailed {
                                    status: response
                                        .status
                                        .unwrap_or_else(|| "failed".into()),
                                    error_message: response
                                        .error
                                        .as_ref()
                                        .map(|e| e.message.clone())
                                        .unwrap_or_else(|| "response failed".into()),
                                    usage: response.usage.map(Usage::from),
                                    raw_response: raw_event["response"].clone(),
                                });
                                return;
                            }
                            ResponseStreamEvent::Error(error) => {
                                Err(error)?;
                            }
                            ResponseStreamEvent::Unknown => {}
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use serde_json::json;

    use super::*;
    use crate::error::AnyResult;
    use crate::interface::ChatMessage;
    use crate::request::DefaultClient;
    use crate::request::RequestError;
    use crate::request::test_client::{Response, ResponseData};
    use crate::testing::QueueStream;
    use bytes::Bytes;
    use reqwest::StatusCode;
    use reqwest::header::HeaderMap;
    use reqwest_eventsource::Event;

    const BASE_URL: &str = "https://example.test/v1";

    fn make_iface(client: DefaultClient) -> OpenaiInterface {
        OpenaiInterface::new(BASE_URL.into(), "sk-test".into(), client)
    }

    fn create_message_event(data: &str) -> Event {
        Event::Message(eventsource_stream::Event {
            event: "message".to_string(),
            data: data.to_string(),
            id: "".to_string(),
            retry: None,
        })
    }

    fn default_events() -> Vec<Result<Event, RequestError>> {
        vec![
            Ok(Event::Open),
            Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-mock-1","status":"in_progress"}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"Hello! "}"#)),
            Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":0,"delta":"How can I help you today?"}"#)),
            Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"msg_1","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"Hello! How can I help you today?"}]}}"#)),
            Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-mock-1","status":"completed","usage":{"input_tokens":12,"output_tokens":18,"total_tokens":30,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":7}}}}"#)),
            Ok(create_message_event("[DONE]")),
        ]
    }

    fn http_ok(body: &str) -> ResponseData {
        ResponseData::Http(Ok(Response {
            body: Bytes::copy_from_slice(body.as_bytes()),
            status: StatusCode::OK,
            headers: HeaderMap::new(),
        }))
    }

    fn sse(events: Vec<Result<Event, RequestError>>) -> ResponseData {
        ResponseData::Sse(QueueStream::from(events))
    }

    fn request_body_value(req: &reqwest::Request) -> serde_json::Value {
        let bytes = req.body().and_then(|b| b.as_bytes()).unwrap_or(&[]);
        serde_json::from_slice(bytes).unwrap()
    }

    // Also tests get_models
    #[tokio::test]
    async fn test_list_models() {
        let mut client = DefaultClient::default();
        client.add_response(
            &format!("{BASE_URL}/models"),
            http_ok(r#"{"data":[{"id":"fake-model"}]}"#),
        );

        let iface = make_iface(client);
        let models = iface.get_models().await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "fake-model");

        let requests = iface.client().inner().get_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method(), reqwest::Method::GET);
        assert_eq!(requests[0].url().as_str(), &format!("{BASE_URL}/models"));
    }

    #[tokio::test]
    async fn test_generate() {
        let mut client = DefaultClient::default();
        client.add_response(&format!("{BASE_URL}/responses"), sse(default_events()));

        let iface = make_iface(client);
        let params = InferenceParams {
            model_id: "gpt-4o",
            system_prompt_parts: vec!["You are a helpful assistant.".to_owned()],
            temperature: 0.75,
            reasoning_effort: Some(ReasoningEffort::Low),
            tools: vec![
                ToolInfo {
                    name: "sh".to_owned(),
                    description: "Run a shell command".to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "command": { "type": "string" },
                        },
                        "required": ["command"],
                        "additionalProperties": false,
                    }),
                },
                ToolInfo {
                    name: "noop".to_owned(),
                    description: "Does nothing".to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "a": { "type": "integer" },
                            "b": { "type": "integer" },
                        },
                        "required": ["a"],
                        "additionalProperties": true,
                    }),
                },
            ],
            input: &[
                ChatMessage::System {
                    content: "You are a helpful assistant.\n".into(),
                },
                ChatMessage::Message { content: "Hello" },
                ChatMessage::Response {
                    content: "Hi there!",
                },
                ChatMessage::Message {
                    content: "How are you?",
                },
            ],
        };

        let stream = iface.generate(params);
        let events: Vec<InferenceEvent> = stream
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();

        assert_eq!(
            events,
            vec![
                InferenceEvent::Created(ResponseCreated {
                    id: "resp-mock-1".into(),
                    status: "in_progress".into(),
                }),
                InferenceEvent::OutputItemAdded(OutputItemEvent {
                    output_index: 0,
                    id: "msg_1".into(),
                    ty: "message".into(),
                    raw: json!({
                        "id": "msg_1",
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": [],
                    }),
                    ..Default::default()
                }),
                InferenceEvent::OutputTextDelta(ItemDelta {
                    output_index: 0,
                    delta: "Hello! ".into(),
                }),
                InferenceEvent::OutputTextDelta(ItemDelta {
                    output_index: 0,
                    delta: "How can I help you today?".into(),
                }),
                InferenceEvent::OutputItemDone(OutputItemEvent {
                    output_index: 0,
                    id: "msg_1".into(),
                    ty: "message".into(),
                    raw: json!({
                        "id": "msg_1",
                        "type": "message",
                        "status": "completed",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "Hello! How can I help you today?"}],
                    }),
                    ..Default::default()
                }),
                InferenceEvent::Completed(ResponseCompleted {
                    status: "completed".into(),
                    usage: Some(Usage {
                        input_tokens: 12,
                        cached_input_tokens: 4,
                        output_tokens: 18,
                        reasoning_tokens: 7,
                        total_tokens: 30,
                    }),
                    raw_response: json!({
                        "id": "resp-mock-1",
                        "status": "completed",
                        "usage": {
                            "input_tokens": 12,
                            "output_tokens": 18,
                            "total_tokens": 30,
                            "input_tokens_details": {"cached_tokens": 4},
                            "output_tokens_details": {"reasoning_tokens": 7},
                        },
                    }),
                }),
            ]
        );

        let requests = iface.client().inner().get_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method(), reqwest::Method::POST);
        assert_eq!(requests[0].url().as_str(), &format!("{BASE_URL}/responses"));

        let body = request_body_value(&requests[0]);
        assert_eq!(body["model"], "gpt-4o");
        assert_eq!(body["temperature"], 0.75);
        assert_eq!(body["reasoning"]["effort"], "low");
        assert_eq!(body["stream"], true);
        assert!(body.get("instructions").is_none());
        assert_eq!(
            body["input"],
            serde_json::json!([
                {"type": "message", "role": "system", "content": "You are a helpful assistant.\n"},
                {"type": "message", "role": "user", "content": "Hello"},
                {"type": "message", "role": "assistant", "content": "Hi there!"},
                {"type": "message", "role": "user", "content": "How are you?"}
            ])
        );
        assert_eq!(
            body["tools"],
            json!([
                {
                    "type": "function",
                    "name": "sh",
                    "description": "Run a shell command",
                    "parameters": {
                        "type": "object",
                        "properties": { "command": { "type": "string" } },
                        "required": ["command"],
                        "additionalProperties": false,
                    },
                    "strict": true,
                },
                {
                    "type": "function",
                    "name": "noop",
                    "description": "Does nothing",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "a": { "type": "integer" },
                            "b": { "type": "integer" },
                        },
                        "required": ["a"],
                        "additionalProperties": true,
                    },
                    "strict": true,
                },
            ])
        );
    }

    #[tokio::test]
    async fn test_missing_usage() {
        let mut client = DefaultClient::default();
        client.add_response(
            &format!("{BASE_URL}/responses"),
            sse(vec![
                Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-custom-1"}}"#)),
                Ok(create_message_event("[DONE]")),
            ]),
        );

        let iface = make_iface(client);
        let params = InferenceParams {
            model_id: "test-model",
            system_prompt_parts: vec![],
            temperature: 0.0,
            reasoning_effort: None,
            tools: vec![],
            input: &[],
        };

        let stream = iface.generate(params);
        let events: Vec<InferenceEvent> = stream
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();

        assert_eq!(
            events,
            vec![InferenceEvent::Completed(ResponseCompleted {
                status: "completed".into(),
                usage: None,
                raw_response: json!({"id": "resp-custom-1"}),
            })]
        );

        let requests = iface.client().inner().get_requests();
        let body = request_body_value(&requests[0]);
        assert!(body.get("tools").is_none());
    }

    #[tokio::test]
    async fn test_thinking_fields() {
        let mut client = DefaultClient::default();
        client.add_response(
            &format!("{BASE_URL}/responses"),
            sse(vec![
                Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-think-1","status":"in_progress"}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}"#)),
                Ok(create_message_event(r#"{"type":"response.reasoning_text.delta","item_id":"rs_1","output_index":0,"delta":"step 1"}"#)),
                Ok(create_message_event(r#"{"type":"response.reasoning_summary_text.delta","item_id":"rs_1","output_index":0,"delta":"step 2"}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[{"type":"summary_text","text":"step 2"}]}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"msg_1","type":"message","status":"in_progress","role":"assistant","content":[]}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_text.delta","item_id":"msg_1","output_index":1,"delta":"done"}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":1,"item":{"id":"msg_1","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"done"}]}}"#)),
                Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-think-1","status":"completed"}}"#)),
                Ok(create_message_event("[DONE]")),
            ]),
        );

        let iface = make_iface(client);
        let params = InferenceParams {
            model_id: "test-model",
            system_prompt_parts: vec![],
            temperature: 0.0,
            reasoning_effort: None,
            tools: vec![],
            input: &[],
        };

        let stream = iface.generate(params);
        let events: Vec<InferenceEvent> = stream
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();

        assert_eq!(
            events,
            vec![
                InferenceEvent::Created(ResponseCreated {
                    id: "resp-think-1".into(),
                    status: "in_progress".into(),
                }),
                InferenceEvent::OutputItemAdded(OutputItemEvent {
                    output_index: 0,
                    id: "rs_1".into(),
                    ty: "reasoning".into(),
                    raw: json!({"id": "rs_1", "type": "reasoning", "summary": []}),
                    ..Default::default()
                }),
                InferenceEvent::ReasoningTextDelta(ItemDelta {
                    output_index: 0,
                    delta: "step 1".into(),
                }),
                InferenceEvent::ReasoningSummaryDelta(ItemDelta {
                    output_index: 0,
                    delta: "step 2".into(),
                }),
                InferenceEvent::OutputItemDone(OutputItemEvent {
                    output_index: 0,
                    id: "rs_1".into(),
                    ty: "reasoning".into(),
                    call_id: None,
                    raw: json!({
                        "id": "rs_1",
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "step 2"}],
                    }),
                    ..Default::default()
                }),
                InferenceEvent::OutputItemAdded(OutputItemEvent {
                    output_index: 1,
                    id: "msg_1".into(),
                    ty: "message".into(),
                    call_id: None,
                    raw: json!({
                        "id": "msg_1",
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": [],
                    }),
                    ..Default::default()
                }),
                InferenceEvent::OutputTextDelta(ItemDelta {
                    output_index: 1,
                    delta: "done".into(),
                }),
                InferenceEvent::OutputItemDone(OutputItemEvent {
                    output_index: 1,
                    id: "msg_1".into(),
                    ty: "message".into(),
                    call_id: None,
                    raw: json!({
                        "id": "msg_1",
                        "type": "message",
                        "status": "completed",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "done"}],
                    }),
                    ..Default::default()
                }),
                InferenceEvent::Completed(ResponseCompleted {
                    status: "completed".into(),
                    usage: None,
                    raw_response: json!({"id": "resp-think-1", "status": "completed"}),
                }),
            ]
        );
    }

    #[tokio::test]
    async fn test_tool_call_fields() {
        let mut client = DefaultClient::default();
        client.add_response(
            &format!("{BASE_URL}/responses"),
            sse(vec![
                Ok(create_message_event(r#"{"type":"response.created","response":{"id":"resp-tool-1","status":"in_progress"}}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","status":"in_progress","name":"get_weather","call_id":"call_1","arguments":""}}"#)),
                Ok(create_message_event(r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":0,"delta":"{\"city\":\"San Francisco\""}"#)),
                Ok(create_message_event(r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":0,"delta":"}"}"#)),
                Ok(create_message_event(r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"fc_1","type":"function_call","status":"completed","name":"get_weather","call_id":"call_1","arguments":"{\"city\":\"San Francisco\"}"}}"#)),
                Ok(create_message_event(r#"{"type":"response.completed","response":{"id":"resp-tool-1","status":"completed"}}"#)),
                Ok(create_message_event("[DONE]")),
            ]),
        );

        let iface = make_iface(client);
        let params = InferenceParams {
            model_id: "test-model",
            system_prompt_parts: vec![],
            temperature: 0.0,
            reasoning_effort: None,
            tools: vec![],
            input: &[],
        };

        let stream = iface.generate(params);
        let events: Vec<InferenceEvent> = stream
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();

        assert_eq!(
            events,
            vec![
                InferenceEvent::Created(ResponseCreated {
                    id: "resp-tool-1".into(),
                    status: "in_progress".into(),
                }),
                InferenceEvent::OutputItemAdded(OutputItemEvent {
                    output_index: 0,
                    id: "fc_1".into(),
                    ty: "function_call".into(),
                    call_id: Some("call_1".into()),
                    tool_name: Some("get_weather".to_owned()),
                    tool_args: Some(String::new()),
                    raw: json!({
                        "id": "fc_1",
                        "type": "function_call",
                        "status": "in_progress",
                        "name": "get_weather",
                        "call_id": "call_1",
                        "arguments": "",
                    }),
                }),
                InferenceEvent::FunctionCallArgsDelta(ItemDelta {
                    output_index: 0,
                    delta: r#"{"city":"San Francisco""#.into(),
                }),
                InferenceEvent::FunctionCallArgsDelta(ItemDelta {
                    output_index: 0,
                    delta: "}".into(),
                }),
                InferenceEvent::OutputItemDone(OutputItemEvent {
                    output_index: 0,
                    id: "fc_1".into(),
                    ty: "function_call".into(),
                    call_id: Some("call_1".into()),
                    tool_name: Some("get_weather".to_owned()),
                    tool_args: Some(r#"{"city":"San Francisco"}"#.into()),
                    raw: json!({
                        "id": "fc_1",
                        "type": "function_call",
                        "status": "completed",
                        "name": "get_weather",
                        "call_id": "call_1",
                        "arguments": r#"{"city":"San Francisco"}"#,
                    }),
                }),
                InferenceEvent::Completed(ResponseCompleted {
                    status: "completed".into(),
                    usage: None,
                    raw_response: json!({"id": "resp-tool-1", "status": "completed"}),
                }),
            ]
        );
    }

    #[tokio::test]
    async fn test_tool_input_items() {
        let mut client = DefaultClient::default();
        client.add_response(
            &format!("{BASE_URL}/responses"),
            sse(vec![Ok(create_message_event("[DONE]"))]),
        );

        let iface = make_iface(client);
        let params = InferenceParams {
            model_id: "test-model",
            system_prompt_parts: vec![],
            temperature: 0.0,
            reasoning_effort: None,
            tools: vec![],
            input: &[
                ChatMessage::ToolCall {
                    call_id: "call_1",
                    name: Cow::Borrowed("add"),
                    arguments: Cow::Borrowed(r#"{"a":1}"#),
                },
                ChatMessage::ToolOutput {
                    call_id: "call_1",
                    output: vec![
                        ToolOutputContent::Text {
                            text: Cow::Borrowed(r#"{"result":3}"#),
                        },
                        ToolOutputContent::Image {
                            url: Cow::Borrowed("data:image/png;base64,AAAA"),
                        },
                    ],
                },
            ],
        };

        let stream = iface.generate(params);
        let events: Vec<AnyResult<InferenceEvent>> = stream.collect().await;
        assert!(events.is_empty());

        let requests = iface.client().inner().get_requests();
        assert_eq!(requests.len(), 1);
        let body = request_body_value(&requests[0]);
        assert_eq!(
            body["input"],
            json!([
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "add",
                    "arguments": r#"{"a":1}"#,
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    "output": [
                        {
                            "type": "input_text",
                            "text": r#"{"result":3}"#,
                        },
                        {
                            "type": "input_image",
                            "image_url": "data:image/png;base64,AAAA",
                        },
                    ],
                },
            ])
        );
    }

    #[tokio::test]
    async fn test_error() {
        let mut client = DefaultClient::default();
        let iface = make_iface(client.clone());
        let url = format!("{BASE_URL}/responses");

        // A top-level error event surfaces as a stream error.
        client.add_response(&url, sse(vec![Ok(create_message_event(r#"{"type":"error","message":"Incorrect API key provided","code":"invalid_api_key"}"#))]));

        let params = InferenceParams {
            model_id: "test-model",
            system_prompt_parts: vec![],
            temperature: 0.0,
            reasoning_effort: None,
            tools: vec![],
            input: &[],
        };

        let stream = iface.generate(params);
        let results: Vec<_> = stream.collect().await;
        assert_eq!(results.len(), 1);
        assert!(results[0].is_err());
        assert_eq!(
            results[0].as_ref().unwrap_err().to_string(),
            "Incorrect API key provided"
        );

        // A failed response surfaces as a Failed event carrying the raw
        // response payload.
        client.add_response(&url, sse(vec![Ok(create_message_event(r#"{"type":"response.failed","response":{"id":"resp-1","status":"failed","error":{"message":"Incorrect API key provided","code":"invalid_api_key"}}}"#))]));

        let params = InferenceParams {
            model_id: "test-model",
            system_prompt_parts: vec![],
            temperature: 0.0,
            reasoning_effort: None,
            tools: vec![],
            input: &[],
        };

        let stream = iface.generate(params);
        let results: Vec<_> = stream.collect().await;
        assert_eq!(results.len(), 1);
        match results[0].as_ref().unwrap() {
            InferenceEvent::Failed(failed) => {
                assert_eq!(failed.status, "failed");
                assert_eq!(failed.error_message, "Incorrect API key provided");
                assert_eq!(failed.raw_response["error"]["code"], "invalid_api_key");
            }
            other => panic!("expected Failed event, got {other:?}"),
        }
    }
}
