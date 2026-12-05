use std::borrow::Cow;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use crate::config::{McpServerConfig, McpServerConfigType};
use crate::mcp::json_rpc::ResponseBody;
use crate::mcp::http::HttpTransport;
use crate::mcp::{McpContext, stdio::StdioTransport};
use crate::request::{RequestError, RequestErrorKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransportErrorKind {
    /// Operation timed out.
    Timeout,
    /// Error reading or writing to process; server may be dead.
    ConnectionError,
    /// Received an invalid response.
    ProtocolError,
    /// Server is permanently shut down.
    Terminated,
}

impl std::fmt::Display for TransportErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => write!(f, "mcp request timed out"),
            Self::ConnectionError => write!(f, "lost connection to mcp server"),
            Self::ProtocolError => write!(f, "invalid response from mcp server"),
            Self::Terminated => write!(f, "mcp server terminated, future requests will fail"),
        }
    }
}

impl std::error::Error for TransportErrorKind {}

#[derive(Debug)]
pub(crate) struct TransportError {
    kind: TransportErrorKind,
    source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

impl TransportError {
    pub(crate) fn new(kind: TransportErrorKind) -> Self {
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

    pub(crate) fn kind(&self) -> TransportErrorKind {
        self.kind
    }
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(source) = self.source.as_ref() {
            write!(f, "{}: {}", self.kind, source)
        } else {
            write!(f, "{}", self.kind)
        }
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|s| &**s as &(dyn std::error::Error + 'static))
    }
}

impl From<TransportErrorKind> for TransportError {
    fn from(value: TransportErrorKind) -> Self {
        Self::new(value)
    }
}

impl From<RequestError> for TransportError {
    fn from(e: RequestError) -> Self {
        let kind = match e.kind() {
            RequestErrorKind::Timeout => TransportErrorKind::Timeout,
            _ => TransportErrorKind::ConnectionError,
        };
        Self::new(kind).with_source(e)
    }
}

impl From<serde_json::Error> for TransportError {
    fn from(e: serde_json::Error) -> Self {
        Self::new(TransportErrorKind::ProtocolError).with_source(e)
    }
}

impl From<std::io::Error> for TransportError {
    fn from(value: std::io::Error) -> Self {
        Self::new(TransportErrorKind::ConnectionError).with_source(value)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TransportRequest {
    pub(crate) method: Cow<'static, str>,
    pub(crate) params: Map<String, Value>,
    pub(crate) notification: bool,
    pub(crate) timeout: Duration,
    /// If true, all types of failures will be retried. Request should be
    /// idempotent. If false, the only failures that will trigger a retry are
    /// those that occur before the request has reached the MCP server.
    pub(crate) retry: bool,
}

/// Abstraction around an MCP transport.
pub(crate) trait Transport: std::fmt::Debug + Send + Sync {
    /// Submits a request to the MCP server.
    ///
    /// If `notification` is false and the server does not supply a response
    /// body, a protocol error is returned.
    fn request(
        &self,
        request: TransportRequest,
    ) -> BoxFuture<'static, Result<Option<ResponseBody>, TransportError>>;
}

pub(crate) fn make_transport(
    context: &McpContext<'_>,
    config: &McpServerConfig,
) -> Box<dyn Transport> {
    match &config.type_ {
        McpServerConfigType::Stdio => {
            Box::new(StdioTransport::new(context, config.name.clone(), &config.command))
        },
        McpServerConfigType::Http { url } => Box::new(HttpTransport::new(
            context,
            config.name.clone(),
            url.clone(),
            &config.command,
        )),
        #[cfg(test)]
        McpServerConfigType::Mock => {
            Box::new(context.mock_transport.as_ref().unwrap().clone())
        },
    }
}
