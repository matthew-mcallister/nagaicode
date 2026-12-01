//! Async HTTP request wrapper library with mock support.

use bytes::Bytes;
use hyper::header::{HeaderValue, USER_AGENT};
use reqwest::header::{CONTENT_TYPE, HeaderMap};
use reqwest_eventsource::{Event, EventSource};
use futures::{Stream, StreamExt};
use reqwest::{Request, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;

#[cfg(not(test))]
pub type DefaultClient = reqwest::Client;
#[cfg(test)]
pub use self::test_client::DefaultClient;

pub(crate) const USER_AGENT_STRING: &str = concat!("nagaicode/", crate::version!());

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestErrorKind {
    Timeout,
    Status,
    Other,
}

impl std::fmt::Display for RequestErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            RequestErrorKind::Timeout => write!(f, "request timed out"),
            RequestErrorKind::Status => write!(f, "bad status"),
            RequestErrorKind::Other => write!(f, "unkown error"),
        }
    }
}

#[derive(Debug)]
pub struct RequestError {
    kind: RequestErrorKind,
    source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

impl RequestError {
    pub(crate) fn new(kind: RequestErrorKind) -> Self {
        Self {
            kind,
            source: None,
        }
    }

    pub(crate) fn with_source(
        mut self,
        source: impl Into<Box<dyn std::error::Error + Send + Sync + 'static>>,
    ) -> Self {
        self.source = Some(source.into());
        self
    }

    pub(crate) fn kind(&self) -> RequestErrorKind {
        self.kind
    }

    pub(crate) fn into_source(
        self,
    ) -> Option<Box<dyn std::error::Error + Send + Sync + 'static>> {
        self.source
    }
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(source) = self.source.as_ref() {
            write!(f, "{}", source)
        } else {
            write!(f, "{}", self.kind)
        }
    }
}

impl std::error::Error for RequestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|s| &**s as &(dyn std::error::Error + 'static))
    }
}

impl From<RequestErrorKind> for RequestError {
    fn from(value: RequestErrorKind) -> Self {
        Self::new(value)
    }
}

impl From<reqwest::Error> for RequestError {
    fn from(e: reqwest::Error) -> Self {
        let kind = if e.is_timeout() {
            RequestErrorKind::Timeout
        } else if e.is_status() {
            RequestErrorKind::Status
        } else {
            RequestErrorKind::Other
        };
        Self::new(kind).with_source(e)
    }
}

impl From<reqwest_eventsource::Error> for RequestError {
    fn from(e: reqwest_eventsource::Error) -> Self {
        match e {
            reqwest_eventsource::Error::Transport(e) => e.into(),
            e => Self::new(RequestErrorKind::Other).with_source(e),
        }
    }
}

impl From<serde_json::Error> for RequestError {
    fn from(e: serde_json::Error) -> Self {
        Self::new(RequestErrorKind::Other).with_source(e)
    }
}

/// Wrapper around reqwest's response type.
pub trait Response: Sized {
    fn status(&self) -> StatusCode;

    fn version(&self) -> String;

    fn headers(&self) -> &HeaderMap;

    fn encoding(&self) -> &'static encoding_rs::Encoding;

    fn bytes_stream(self) -> impl Stream<Item = Result<Bytes, RequestError>>;

    #[allow(async_fn_in_trait)]
    async fn text(self) -> Result<String, RequestError>;

    #[allow(async_fn_in_trait)]
    async fn json<T: DeserializeOwned>(self) -> Result<T, RequestError>;

    fn error_for_status(self) -> Result<Self, RequestError>;
}

impl Response for reqwest::Response {
    fn status(&self) -> StatusCode {
        self.status()
    }

    fn version(&self) -> String {
        version_string(reqwest::Response::version(self))
    }

    fn headers(&self) -> &HeaderMap {
        self.headers()
    }

    fn encoding(&self) -> &'static encoding_rs::Encoding {
        response_encoding(self.headers())
    }

    fn bytes_stream(self) -> impl Stream<Item = Result<Bytes, RequestError>> {
        reqwest::Response::bytes_stream(self).map(|chunk| chunk.map_err(RequestError::from))
    }

    async fn text(self) -> Result<String, RequestError> {
        let encoding = self.encoding();
        let body = self.bytes().await?;
        Ok(decode_text(&body, encoding))
    }

    async fn json<T: DeserializeOwned>(self) -> Result<T, RequestError> {
        Ok(self.json().await?)
    }

    fn error_for_status(self) -> Result<Self, RequestError> {
        Ok(self.error_for_status()?)
    }
}

fn response_encoding(headers: &HeaderMap) -> &'static encoding_rs::Encoding {
    let charset = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .and_then(|mime| mime.get_param("charset").map(|charset| charset.as_str().to_owned()));
    charset
        .as_deref()
        .and_then(|charset| encoding_rs::Encoding::for_label(charset.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8)
}

fn decode_text(body: &[u8], encoding: &'static encoding_rs::Encoding) -> String {
    let (text, _, _) = encoding.decode(body);
    text.into_owned()
}

fn version_string(version: reqwest::Version) -> String {
    match version {
        reqwest::Version::HTTP_09 => "0.9",
        reqwest::Version::HTTP_10 => "1.0",
        reqwest::Version::HTTP_11 => "1.1",
        reqwest::Version::HTTP_2 => "2.0",
        reqwest::Version::HTTP_3 => "3.0",
        _ => "",
    }
    .to_owned()
}

pub trait Client {
    type Response: Response;

    /// Executes a standard HTTP request.
    #[allow(async_fn_in_trait)]
    async fn execute(&self, request: Request) -> Result<Self::Response, RequestError>;

    /// Constructs a pollable event source for an SSE endpoint.
    fn stream(&self, request: Request) -> impl Stream<Item = Result<Event, RequestError>>;
}

impl Client for reqwest::Client {
    type Response = reqwest::Response;

    async fn execute(&self, mut request: Request) -> Result<Self::Response, RequestError> {
        request.headers_mut().insert(USER_AGENT, HeaderValue::from_static(USER_AGENT_STRING));
        Ok(self.execute(request).await?)
    }

    fn stream(&self, request: Request) -> impl Stream<Item = Result<Event, RequestError>> {
        EventSource::new(RequestBuilder::from_parts(self.clone(), request))
            .unwrap()
            .map(|res| res.map_err(RequestError::from))
    }
}

#[cfg(test)]
pub mod test_client {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use fnv::FnvHashMap;
    use bytes::Bytes;
    use futures::Stream;
    use reqwest::{Request, StatusCode};
    use reqwest::header::HeaderMap;
    use reqwest_eventsource::Event;

    use crate::testing::QueueStream;
    use super::{Client, RequestError, RequestErrorKind};
    use reqwest_eventsource::Error as SseError;

    #[derive(Clone, Debug)]
    pub struct Response {
        pub body: Bytes,
        pub status: StatusCode,
        pub headers: HeaderMap,
    }

    impl super::Response for Response {
        fn status(&self) -> StatusCode {
            self.status
        }

        fn version(&self) -> String {
            "1.1".to_owned()
        }

        fn headers(&self) -> &HeaderMap {
            &self.headers
        }

        fn encoding(&self) -> &'static encoding_rs::Encoding {
            super::response_encoding(&self.headers)
        }

        fn bytes_stream(self) -> impl Stream<Item = Result<Bytes, RequestError>> {
            futures::stream::iter([Ok::<Bytes, RequestError>(self.body)])
        }

        async fn text(self) -> Result<String, RequestError> {
            let encoding = self.encoding();
            Ok(super::decode_text(&self.body, encoding))
        }

        async fn json<T: serde::de::DeserializeOwned>(self) -> Result<T, RequestError> {
            Ok(serde_json::from_slice(&self.body)?)
        }

        fn error_for_status(self) -> Result<Self, RequestError> {
            if self.status.is_client_error() || self.status.is_server_error() {
                let source = std::io::Error::other(format!("HTTP status error: {}", self.status));
                Err(RequestError::new(RequestErrorKind::Status).with_source(source))
            } else {
                Ok(self)
            }
        }
    }

    #[derive(Debug)]
    pub enum ResponseData {
        Http(Result<Response, RequestError>),
        Sse(QueueStream<Result<Event, RequestError>>),
    }

    #[derive(Debug, Default)]
    struct DefaultClientInner {
        /// Maps endpoints to queued responses
        response_data: FnvHashMap<String, VecDeque<ResponseData>>,
        /// Logs all requests
        requests: Vec<Request>,
    }

    /// Mock client for tests. Yields response data based on URL.
    ///
    /// Popping the wrong kind of event data for a request (a stream for a
    /// standard request or a standard response for an SSE request) causes a
    /// panic.
    #[derive(Clone, Debug, Default)]
    pub struct DefaultClient {
        inner: Arc<Mutex<DefaultClientInner>>,
        real: Option<reqwest::Client>,
    }

    impl DefaultClient {
        pub fn real() -> Self {
            Self {
                inner: Default::default(),
                real: Some(reqwest::Client::new()),
            }
        }

        /// Enqueues a response.
        pub fn add_response(
            &mut self,
            url: &str,
            response: ResponseData,
        ) {
            let mut inner = self.inner.lock().unwrap();
            inner.response_data
                .entry(url.to_owned())
                .or_default()
                .push_back(response);
        }

        /// Enqueues multiple responses.
        pub fn add_responses(
            &mut self,
            url: &str,
            responses: impl IntoIterator<Item = ResponseData>,
        ) {
            let mut inner = self.inner.lock().unwrap();
            let queue = inner.response_data.entry(url.to_owned()).or_default();
            queue.extend(responses);
        }

        /// Clears all pending responses.
        pub fn clear_responses(&self) {
            let mut inner = self.inner.lock().unwrap();
            inner.response_data.clear();
        }

        /// Returns (a copy of) all requests made to the client.
        pub fn get_requests(&self) -> Vec<Request> {
            let inner = self.inner.lock().unwrap();
            inner.requests
                .iter()
                .filter_map(|r| r.try_clone())
                .collect()
        }

        /// Clears all recorded requests.
        pub fn clear_requests(&self) {
            let mut inner = self.inner.lock().unwrap();
            inner.requests.clear();
        }
    }

    impl Client for DefaultClient {
        type Response = Response;

        async fn execute(&self, request: Request) -> Result<Self::Response, RequestError> {
            if let Some(client) = &self.real {
                let response = client.execute(request).await?;
                let status = response.status();
                let headers = response.headers().clone();
                let body = response.bytes().await?;
                return Ok(Response { body, status, headers });
            }
            let url = request.url().to_string();
            let mut inner = self.inner.lock().unwrap();
            inner.requests.push(request);
            let data = inner
                .response_data
                .get_mut(&url)
                .and_then(VecDeque::pop_front);
            match data {
                Some(ResponseData::Http(res)) => res,
                Some(ResponseData::Sse(_)) => panic!("wrong response type url={url}"),
                None => panic!("empty queue url={url}"),
            }
        }

        fn stream(&self, request: Request) -> impl Stream<Item = Result<Event, RequestError>> {
            if self.real.is_some() {
                panic!("real client does not support streaming");
            }
            let url = request.url().to_string();
            let mut inner = self.inner.lock().unwrap();
            inner.requests.push(request);
            let data = inner
                .response_data
                .get_mut(&url)
                .and_then(VecDeque::pop_front);
            match data {
                Some(ResponseData::Sse(mut stream)) => {
                    stream.0.push_back(Err(SseError::StreamEnded.into()));
                    stream
                }
                Some(ResponseData::Http(_)) => panic!("wrong response type url={url}"),
                None => panic!("empty queue url={url}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DefaultClient, RequestError, Response as ResponseTrait};
    use super::test_client::{ResponseData, Response};
    use crate::request::Client;
    use crate::testing::QueueStream;
    use bytes::Bytes;
    use futures::StreamExt;
    use reqwest::{Method, StatusCode};
    use reqwest::header::HeaderMap;
    use reqwest_eventsource::Event;
    use serde::Deserialize;

    fn build_request(method: Method, url: &str) -> reqwest::Request {
        reqwest::Client::new()
            .request(method, url)
            .build()
            .unwrap()
    }

    fn make_response(status: StatusCode, body: impl Into<Bytes>) -> ResponseData {
        ResponseData::Http(Ok(Response {
            body: body.into(),
            status,
            headers: HeaderMap::new(),
        }))
    }

    #[tokio::test]
    async fn test_mock_client() {
        #[derive(Deserialize)]
        struct Body {
            key: String,
        }

        let mut client = DefaultClient::default();

        let ok_url = "https://example.com/api";
        client.add_response(ok_url, make_response(StatusCode::OK, r#"{"key":"value"}"#));

        // test GET 200
        let response = client.execute(build_request(Method::GET, ok_url)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().is_empty());

        let response = response.error_for_status().unwrap();
        let body: Body = response.json().await.unwrap();
        assert_eq!(body.key, "value");

        let requests = client.get_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method(), Method::GET);
        assert_eq!(requests[0].url().as_str(), ok_url);

        client.clear_requests();
        assert!(client.get_requests().is_empty());

        // test 404
        let err_url = "https://example.com/missing";
        client.add_response(err_url, make_response(StatusCode::NOT_FOUND, String::new()));
        let err_response = client.execute(build_request(Method::GET, err_url)).await.unwrap();
        assert_eq!(err_response.status(), StatusCode::NOT_FOUND);
        assert!(err_response.error_for_status().is_err());

        // test SSE
        let event = eventsource_stream::Event {
            event: "my-event".into(),
            data: r#"{"the":"data"}"#.into(),
            id: "the-id".into(),
            retry: None,
        };
        let stream_url = "https://example.com/stream";
        let events: Vec<Result<Event, RequestError>> = vec![Ok(Event::Open), Ok(Event::Message(event.clone()))];
        client.add_response(
            stream_url,
            ResponseData::Sse(QueueStream::from(events)),
        );
        let stream = client.stream(build_request(Method::POST, stream_url));
        let collected: Vec<Result<Event, RequestError>> = stream.collect().await;
        assert_eq!(collected.len(), 3);
        assert!(matches!(collected[0], Ok(Event::Open)));
        assert_eq!(collected[1].as_ref().ok(), Some(&Event::Message(event)));
        assert_eq!(
            collected[2].as_ref().unwrap_err().to_string(),
            "Stream ended",
        );

        let requests = client.get_requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].method(), Method::POST);
        assert_eq!(requests[1].url().as_str(), stream_url);

        // multiple responses served in order
        let multi_url = "https://example.com/multi";
        client.add_responses(multi_url, [
            make_response(StatusCode::OK, "1"),
            make_response(StatusCode::OK, "2"),
        ]);
        for expected in ["1", "2"] {
            let resp = client.execute(build_request(Method::GET, multi_url)).await.unwrap();
            assert_eq!(&resp.body[..], expected.as_bytes());
        }

        // clear_responses
        client.add_response(multi_url, make_response(StatusCode::OK, "stale"));
        client.clear_responses();
        client.add_response(multi_url, make_response(StatusCode::OK, "fresh"));
        let resp = client.execute(build_request(Method::GET, multi_url)).await.unwrap();
        assert_eq!(&resp.body[..], &b"fresh"[..]);
    }
}
