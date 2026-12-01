// TODO: Cache downloaded files
use std::borrow::Cow;
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use fnv::FnvHashMap;
use futures::future::BoxFuture;
use futures::{Stream, StreamExt};
use mime::Mime;
use reqwest::header::{ACCEPT_ENCODING, HeaderMap, HeaderValue};
use reqwest::{Method, Request, Url};
use serde_json::{Value, json};

use crate::error::AnyResult;
use crate::interface::ToolOutputContent;
use crate::item::ToolRenderInfo;
use crate::query::{DataQuery, QueryError, QueryField};
use crate::request::{Client, DefaultClient, Response as ResponseTrait};
use crate::tools::{InterfaceToolOutput, Tool, ToolCallInfo, ToolCreateArgs, ToolRenderer};
use crate::tools::read::paginate;
use crate::ui::render_item::{ErrorRenderItem, SystemRenderItem, RenderItem};

const TIMEOUT_SECS: u64 = 120;
const MAX_CONTENT_LENGTH: u64 = 1_000_000;

/// Fetches text documents from the web, including HTML.
/// 
/// HTML documents are automatically converted to Markdown. Documents
/// are paginated just as text files are. MIME type will be inferred
/// from the Content-Type header if possible, otherwise an attempt will
/// be made to infer it from the response body.
/// 
/// Limits:
/// - Body limited to 1MB
/// - Lines truncated at 2000 bytes
// TODO: Configuration
#[derive(Debug)]
pub struct WebFetchTool {
    input_schema: Value,
}

impl WebFetchTool {
    pub fn new(_args: &ToolCreateArgs) -> Self {
        Self {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "max_lines": { "type": "integer", "minimum": 1 },
                },
                "required": ["url", "start_line", "max_lines"],
                "additionalProperties": false,
            }),
        }
    }

    async fn do_fetch<'a>(
        &'a self,
        client: &DefaultClient,
        url: &Url,
        start_line: i64,
        max_lines: i64,
    ) -> AnyResult<Value> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(anyhow!("unsupported URL scheme '{}'", url.scheme()));
        }

        let mut request = Request::new(Method::GET, url.clone());
        request.headers_mut().insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        *request.timeout_mut() = Some(Duration::from_secs(TIMEOUT_SECS));

        let start = Instant::now();
        let response = Client::execute(client, request).await?;
        let status = ResponseTrait::status(&response);
        let version = ResponseTrait::version(&response);
        let headers = header_map_to_json(ResponseTrait::headers(&response));
        let kind = declared_kind(header_value(&headers, "content-type"))?;
        if let Some(length) = content_length(&headers) {
            if length > MAX_CONTENT_LENGTH {
                return Err(anyhow!(
                    "content too large ({})",
                    format_content_length(length)
                ));
            }
        }

        let encoding = ResponseTrait::encoding(&response);
        let mut buffer = Vec::with_capacity(MAX_CONTENT_LENGTH as usize);
        let stream = ResponseTrait::bytes_stream(response);
        read_to_limit(&mut buffer, stream, MAX_CONTENT_LENGTH as usize).await?;
        let response_time = start.elapsed().as_secs_f64();
        let kind = kind.map_or_else(|| inferred_kind(&buffer), Ok)?;
        let (body, _, _) = encoding.decode(&buffer);
        let body = if matches!(kind, DocKind::Html) {
            html_to_markdown_rs::convert(&body, None)?.content.unwrap_or("".into())
        } else {
            body.into_owned()
        };

        let (content, num_lines, next_line) =
            paginate(body.split_inclusive('\n').map(Ok), start_line, max_lines)?;
        let mut output = json!({
            "url": url.as_str(),
            "version": version,
            "status": status.as_u16(),
            "headers": headers,
            "response_time": response_time,
            "content": content,
            "num_lines": num_lines,
        });
        if let Some(next_line) = next_line {
            output["next_line"] = json!(next_line);
        }
        Ok(output)
    }
}

impl DataQuery for WebFetchTool {
    fn query_field<'a>(&'a self, field: &str) -> Result<QueryField<'a>, QueryError> {
        match field {
            "" => Ok(QueryField::Value(json!({
                "name": self.name(),
                "renderer": self.query("/renderer")?,
            }))),
            "name" => Ok(QueryField::Value(json!(self.name()))),
            "renderer" => Ok(QueryField::Value(json!(self.renderer()))),
            _ => Err(QueryError::InvalidField(field.to_string())),
        }
    }
}

impl Tool for WebFetchTool {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn description(&self) -> &str {
        "Fetches a text document from the web. Start line is 1-indexed. \
        Output includes next line offset for pagination. Lines truncated at \
        2000 bytes max. HTML will be converted to markdown."
    }

    fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    fn renderer(&self) -> &str {
        "web_fetch"
    }

    fn call<'a>(
        &'a self,
        info: ToolCallInfo<'a>,
    ) -> BoxFuture<'a, AnyResult<Value>> {
        Box::pin(async move { 
            let input = info.input;
            let invalid = || anyhow!("arguments don't match schema");
            let url = input
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(invalid)?;
            let start_line = input
                .get("start_line")
                .and_then(Value::as_i64)
                .ok_or_else(invalid)?;
            let max_lines = input
                .get("max_lines")
                .and_then(Value::as_i64)
                .ok_or_else(invalid)?;
            if max_lines < 1 {
                return Err(invalid());
            }
            let url = Url::parse(url).map_err(|e| anyhow!("invalid url: {e}"))?;
            self.do_fetch(
                info.client,
                &url,
                start_line,
                max_lines,
            ).await.map_err(|e| anyhow!("{url}: {e}"))
        })
    }
}

#[derive(Debug)]
pub struct WebFetchRenderer;

impl DataQuery for WebFetchRenderer {
    fn query_field<'a>(&'a self, field: &str) -> Result<QueryField<'a>, QueryError> {
        match field {
            "" => Ok(QueryField::Value(json!({
                "name": self.name(),
            }))),
            "name" => Ok(QueryField::Value(json!(self.name()))),
            _ => Err(QueryError::InvalidField(field.to_string())),
        }
    }
}

impl ToolRenderer for WebFetchRenderer {
    fn name(&self) -> &str {
        "web_fetch"
    }

    fn render_to_ui(&self, info: &ToolRenderInfo) -> AnyResult<Box<dyn RenderItem>> {
        let input = info.args;
        let url = input
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid tool input"))?;
        let status = info
            .output
            .get("status")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("invalid tool output"))?;
        if status >= 400 {
            return Ok(Box::new(ErrorRenderItem::new(format!(
                "Failed to fetch {url} (HTTP {status})"
            ))));
        }
        let message = match get_content_length(info.output) {
            Some(length) => format!("Fetched {url} ({})", format_content_length(length)),
            None => format!("Fetched {url}"),
        };
        Ok(Box::new(SystemRenderItem::new(message)))
    }

    fn render_to_model(&self, info: &ToolRenderInfo) -> AnyResult<InterfaceToolOutput> {
        let output = info.output;
        let status = output
            .get("status")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("invalid tool output"))?;
        let content = output
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid tool output"))?;
        let num_lines = output
            .get("num_lines")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("invalid tool output"))?;
        let mut meta = format!("status {status}");
        if let Some(length) = get_content_length(output) {
            meta.push_str(&format!("\nfetched {}", format_content_length(length)));
        }
        if let Some(content_type) = get_header(output, "content-type") {
            meta.push_str(&format!("\nfile type: {content_type}"));
        }
        meta.push_str(&format!("\nread {num_lines} lines"));
        match output.get("next_line").and_then(Value::as_i64) {
            Some(next_line) => meta.push_str(&format!("\nnext line: {next_line}")),
            None => meta.push_str("\nreached end of document"),
        }
        // TODO maybe: Infer filetype if MIME missing
        Ok(InterfaceToolOutput {
            content: vec![
                ToolOutputContent::Text {
                    text: Cow::Owned(meta),
                },
                ToolOutputContent::Text {
                    text: Cow::Owned(content.to_owned()),
                },
            ],
        })
    }
}

fn get_header<'a>(output: &'a Value, name: &str) -> Option<&'a str> {
    header_value(output.get("headers")?, name)
}

fn header_value<'a>(headers: &'a Value, name: &str) -> Option<&'a str> {
    match headers.get(name)? {
        Value::String(value) => Some(value),
        Value::Array(values) => values.first()?.as_str(),
        _ => None,
    }
}

fn get_content_length(output: &Value) -> Option<u64> {
    content_length(output.get("headers")?)
}

fn content_length(headers: &Value) -> Option<u64> {
    header_value(headers, "content-length")?.trim().parse().ok()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DocKind {
    Html,
    Text,
}

fn classify(mime: &Mime) -> AnyResult<DocKind> {
    Ok(match (
        mime.type_().to_string().to_lowercase().as_str(),
        mime.subtype().to_string().to_lowercase().as_str(),
        mime.suffix().map(|s| s.to_string().to_lowercase()).as_deref(),
    ) {
        ("text", "html", _) => DocKind::Html,
        ("text", _, _) => DocKind::Text,
        ("application", "xhtml", Some("xml")) => DocKind::Html,
        (_, _, Some("json" | "xml")) => DocKind::Text,
        (
            "application",
                | "json"
                | "xml"
                | "javascript"
                | "x-javascript"
                | "toml"
                | "yaml"
                | "x-yaml",
            _,
        ) => DocKind::Text,
        _ => return Err(anyhow!("unsupported content type '{mime}'")),
    })
}

fn declared_kind(content_type: Option<&str>) -> AnyResult<Option<DocKind>> {
    let Some(content_type) = content_type else { return Ok(None) };
    let Ok(mime) = content_type.parse::<Mime>() else { return Ok(None) };
    if mime.subtype() == "octet-stream" { return Ok(None); }
    Ok(Some(classify(&mime)?))
}

fn inferred_kind(body: &[u8]) -> AnyResult<DocKind> {
    let mime = todo!();
    classify(mime)
}

fn format_content_length(length: u64) -> String {
    if length <= 9_999 {
        format!("{length} bytes")
    } else {
        format!("{:.1} kb", length as f64 / 1000.0)
    }
}

async fn read_to_limit<W: Write, E: std::error::Error + Send + Sync + 'static>(
    mut dst: W,
    stream: impl Stream<Item = Result<impl AsRef<[u8]>, E>>,
    max_len: usize,
) -> AnyResult<usize> {
    let mut total = 0;
    tokio::pin!(stream);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let chunk = chunk.as_ref();
        if total + chunk.len() > max_len {
            return Err(anyhow!(
                "content too large ({})",
                format_content_length(max_len as u64)
            ));
        }
        dst.write_all(chunk)?;
        total += chunk.len();
    }
    Ok(total)
}

fn header_map_to_json(headers: &HeaderMap) -> Value {
    let mut map: FnvHashMap<String, Vec<String>> = Default::default();
    for (name, value) in headers {
        let key = name.as_str().to_owned();
        // XXX: Could stand to handle non-utf8 headers better
        let value = String::from_utf8_lossy(value.as_bytes()).to_lowercase();
        map.entry(key).or_default().push(value);
    }

    fn map_values(mut values: Vec<String>) -> Value {
        if values.len() == 1 {
            Value::String(values.pop().unwrap())
        } else {
            Value::Array(values.into_iter().map(Value::String).collect())
        }
    }

    let map: serde_json::Map<String, Value> = map
        .into_iter()
        .map(|(name, values)| (name, map_values(values)))
        .collect();

    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use reqwest::StatusCode;
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

    use crate::app::App;
    use crate::request::test_client::{Response, ResponseData};
    use bytes::Bytes;

    fn input(url: &str) -> Value {
        json!({ "url": url, "start_line": 1, "max_lines": 10 })
    }

    fn info<'a>(args: &'a Value, output: &'a Value) -> ToolRenderInfo<'a> {
        ToolRenderInfo { tool_name: "web_fetch", cwd: Path::new(""), args, output }
    }

    struct Fixture {
        app: App,
        tool: WebFetchTool,
    }

    impl Fixture {
        fn new() -> Self {
            let app = App::new().unwrap();
            let tool = WebFetchTool::new(&app.tool_create_args());
            Self { app, tool }
        }
        
        async fn fetch(
            &mut self,
            url: &str,
            status: StatusCode,
            body: impl AsRef<[u8]>,
            headers: &[(&str, &str)],
        ) -> AnyResult<Value> {
            let input = input(url);
            self.fetch_with(url, status, body, headers, &input).await
        }

        async fn fetch_with(
            &mut self,
            url: &str,
            status: StatusCode,
            body: impl AsRef<[u8]>,
            headers: &[(&str, &str)],
            input: &Value,
        ) -> AnyResult<Value> {
            let mut header_map = HeaderMap::new();
            for (name, value) in headers {
                header_map.insert(
                    HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                );
            }
            self.app.client_mut().add_response(url, ResponseData::Http(Ok(Response {
                body: Bytes::copy_from_slice(body.as_ref()),
                status,
                headers: header_map,
            })));
            self.tool
                .call(self.app.tool_call_info("web_fetch", input))
                .await
        }
    }

    #[tokio::test]
    async fn test_success() {
        let mut f = Fixture::new();
        let url = "https://example.com/";
        let headers = [("content-type", "text/plain"), ("content-length", "5")];
        let output = f.fetch(url, StatusCode::OK, "hello", &headers).await.unwrap();
        assert_eq!(output.get("status"), Some(&Value::Number(200.into())));
        assert_eq!(output["content"], json!("hello"));
        assert_eq!(output["num_lines"], json!(1));
        assert_eq!(output.get("next_line"), None);
    }

    #[tokio::test]
    async fn test_missing_content_length() {
        let mut f = Fixture::new();
        let url = "https://example.com/";
        let headers = [("content-type", "text/plain")];
        let output = f.fetch(url, StatusCode::OK, "hello", &headers).await.unwrap();
        assert_eq!(output["content"], json!("hello"));
        assert_eq!(output["num_lines"], json!(1));
    }

    #[tokio::test]
    async fn test_missing_content_type() {
        let mut f = Fixture::new();
        let url = "https://example.com/";

        // Detects plaintext
        let output = f.fetch(url, StatusCode::OK, "Hello, world", &[]).await.unwrap();
        assert_eq!(output["content"], json!("Hello, world"));

        // Detects HTML
        let output = f.fetch(url, StatusCode::OK, "<html><body><h1>Hello world</h1></body></html>", &[]).await.unwrap();
        assert_eq!(output["content"], json!("# Hello world"));

        // Chokes on PNG header
        let err = f.fetch(url, StatusCode::OK, b"\x89PNG\x0D\x0A\x1A\x0A", &[]).await.unwrap_err();
        assert_eq!(err.to_string(), "unsupported content type: 'image/png'");

        // Chokes on random binary
        let err = f.fetch(url, StatusCode::OK, [255, 255, 255, 255], &[]).await.unwrap_err();
        assert_eq!(err.to_string(), "unknown content type");
    }

    #[tokio::test]
    async fn test_content_too_large() {
        let mut f = Fixture::new();
        let url = "https://example.com/";
        let headers = [("content-type", "text/plain")];
        let body = "a".repeat(MAX_CONTENT_LENGTH as usize + 1);
        let err = f.fetch(url, StatusCode::OK, &body, &headers).await.unwrap_err();
        assert_eq!(err.to_string(), "https://example.com/: content too large (1000.0 kb)");
    }

    #[tokio::test]
    async fn test_html_conversion() {
        let mut f = Fixture::new();
        let url = "https://example.com/";
        let html = "<h1>Title</h1><p>Body</p>";
        let headers = [("content-type", "text/html; charset=utf-8"), ("content-length", "25")];

        let input = json!({ "url": url, "start_line": 1, "max_lines": 10 });
        let output = f
            .fetch_with(url, StatusCode::OK, html, &headers, &input)
            .await
            .unwrap();
        assert_eq!(output["content"], json!("# Title\n\nBody\n"));
        assert_eq!(output["num_lines"], json!(3));
        assert_eq!(output.get("next_line"), None);

        // Pagination applies to the converted markdown, not the raw HTML.
        let input = json!({ "url": url, "start_line": 1, "max_lines": 2 });
        let output = f
            .fetch_with(url, StatusCode::OK, html, &headers, &input)
            .await
            .unwrap();
        assert_eq!(output["content"], json!("# Title\n\n"));
        assert_eq!(output["num_lines"], json!(2));
        assert_eq!(output["next_line"], json!(3));
    }

    #[tokio::test]
    async fn test_content_size() {
        let mut f = Fixture::new();
        let url = "https://example.com/";
        let input = input(url);
        let headers = [("content-type", "text/plain"), ("content-length", "1234")];
        let output = f.fetch(url, StatusCode::OK, "hello", &headers).await.unwrap();
        let item = WebFetchRenderer.render_to_ui(&info(&input, &output)).unwrap();
        assert_eq!(item.query("/type").unwrap(), json!("help"));
        assert_eq!(
            item.query("/value").unwrap(),
            json!("Fetched https://example.com/ (1234 bytes)")
        );

        let headers = [("content-type", "text/plain"), ("content-length", "10000")];
        let output = f.fetch(url, StatusCode::OK, "hello", &headers).await.unwrap();
        let item = WebFetchRenderer.render_to_ui(&info(&input, &output)).unwrap();
        assert_eq!(item.query("/type").unwrap(), json!("help"));
        assert_eq!(
            item.query("/value").unwrap(),
            json!("Fetched https://example.com/ (10.0 kb)")
        );
    }

    #[tokio::test]
    async fn test_render_interface() {
        let mut f = Fixture::new();
        let url = "https://example.com/";
        let input = input(url);
        let headers = [("content-type", "text/plain"), ("content-length", "1234")];
        let output = f.fetch(url, StatusCode::OK, "hello", &headers).await.unwrap();
        let result = WebFetchRenderer.render_to_model(&info(&input, &output)).unwrap();
        assert_eq!(
            result.content,
            vec![
                ToolOutputContent::Text {
                    text: Cow::Owned("\
                        status 200\n\
                        fetched 1234 bytes\n\
                        file type: text/plain\n\
                        read 1 lines\n\
                        reached end of document\
                    ".to_owned()),
                },
                ToolOutputContent::Text {
                    text: Cow::Owned("hello".to_owned()),
                },
            ]
        );

        let headers = [("content-type", "text/plain"), ("content-length", "10000")];
        let output = f.fetch(url, StatusCode::INTERNAL_SERVER_ERROR, "hello", &headers).await.unwrap();
        let result = WebFetchRenderer.render_to_model(&info(&input, &output)).unwrap();
        assert_eq!(
            result.content,
            vec![
                ToolOutputContent::Text {
                    text: Cow::Owned("\
                        status 500\n\
                        fetched 10.0 kb\n\
                        file type: text/plain\n\
                        read 1 lines\n\
                        reached end of document\
                    ".to_owned()),
                },
                ToolOutputContent::Text {
                    text: Cow::Owned("hello".to_owned()),
                },
            ]
        );
    }
}
