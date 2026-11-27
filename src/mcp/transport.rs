use std::borrow::Cow;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::Value;

use crate::config::{McpServerConfig, McpServerConfigType};
use crate::json_rpc::ResponseBody;
use crate::mcp::http::HttpTransport;
use crate::mcp::{McpContext, stdio::StdioTransport};

// TODO: Should make this TransportErrorKind and allow TransportError to hold
// an error chain
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TransportError {
    /// Operation timed out.
    Timeout,
    /// Error reading or writing to process; server may be dead.
    ConnectionError,
    /// Received an invalid response.
    ProtocolError,
    /// Server is permanently shut down.
    Terminated,
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => write!(f, "request timed out"),
            Self::ConnectionError => write!(f, "lost connection to mcp server"),
            Self::ProtocolError => write!(f, "invalid response from mcp server"),
            Self::Terminated => write!(f, "mcp server terminated, future requests will fail"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<serde_json::Error> for TransportError {
    fn from(_: serde_json::Error) -> Self {
        Self::ProtocolError
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TransportRequest {
    pub(crate) method: Cow<'static, str>,
    pub(crate) params: Value,
    pub(crate) timeout: Duration,
    /// If true, all types of failures will be retried. Request should be
    /// idempotent. If false, the only failures that will trigger a retry are
    /// those that occur before the request has reached the MCP server.
    pub(crate) retry: bool,
}

/// Abstraction around an MCP transport.
pub(crate) trait Transport: std::fmt::Debug + Send + Sync {
    /// Submits a request to the MCP server.
    fn request(
        &self,
        request: TransportRequest,
    ) -> BoxFuture<'static, Result<ResponseBody, TransportError>>;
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
    }
}
