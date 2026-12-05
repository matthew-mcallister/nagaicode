use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::future::join_all;
use log::{error, debug};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::config::{Config, McpServerConfig};
use crate::error::AnyResult;
use crate::mcp::json_rpc::{ClientInfo, ErrorStd, PROTOCOL_VERSION, ResponseBody, value_into_object};
use crate::mcp::tool::{McpTool, McpToolDef};
use crate::mcp::transport::{
    Transport, TransportError as TransportError, TransportRequest, make_transport,
};
use crate::request::DefaultClient;
use crate::task::{Task, TaskContext};
use crate::tools::ToolRegistry;

mod http;
pub mod json_rpc;
#[cfg(test)]
pub(crate) mod mock;
mod stdio;
pub(crate) mod tool;
mod transport;

#[cfg(test)]
use crate::mcp::mock::MockTransport;

#[derive(Debug)]
pub(crate) struct McpContext<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) config: &'a Config,
    pub(crate) tool_registry: &'a ToolRegistry,
    pub(crate) client: &'a DefaultClient,
    pub(crate) timeout: Duration,
    #[cfg(test)]
    pub(crate) mock_transport: Option<MockTransport>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolsListResult {
    tools: Vec<McpToolDef>,
}

#[derive(Debug)]
struct McpDiscoveryInfo {
    tools: Vec<McpToolDef>,
}

#[derive(Debug)]
pub(crate) struct McpServer {
    config: McpServerConfig,
    transport: Box<dyn Transport>,
    timeout: Duration,
    tool_timeout: Duration,
}

impl McpServer {
    fn from_config(
        context: &McpContext<'_>,
        config: McpServerConfig,
    ) -> Self {
        Self {
            transport: make_transport(context, &config),
            config,
            timeout: context.timeout,
            tool_timeout: Duration::from_secs_f64(context.config.agent.tool_timeout),
        }
    }

    async fn request(&self, request: TransportRequest) -> Result<Option<ResponseBody>, TransportError> {
        self.transport.request(request).await
    }

    async fn initialize(&self) -> AnyResult<()> {
        // TODO maybe: Add a config option to specify the MCP server protocol
        // version. Skip initialization for servers which support the latest
        // protocol.
        let body = self.request(TransportRequest {
            method: "initialize".into(),
            params: value_into_object(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": Map::new(),
                "clientInfo": serde_json::to_value(&ClientInfo).unwrap(),
            })).unwrap(),
            notification: false,
            timeout: self.timeout,
            retry: true,
        }).await?;
        if let Some(ResponseBody::Error(e)) = body { Err(ErrorStd(e))?; }
        self.request(TransportRequest {
            method: "notifications/initialized".into(),
            params: Map::new(),
            notification: true,
            timeout: self.timeout,
            retry: true,
        }).await?;
        Ok(())
    }

    async fn list_tools(&self) -> AnyResult<ToolsListResult> {
        let body = self.request(TransportRequest {
            method: "tools/list".into(),
            params: Map::new(),
            notification: false,
            timeout: self.timeout,
            retry: true,
        }).await?;
        let result = match body.unwrap() {
            ResponseBody::Result(result) => result,
            ResponseBody::Error(e) => Err(ErrorStd(e))?,
        };
        Ok(serde_json::from_value(result)?)
    }

    async fn discover(&self) -> AnyResult<McpDiscoveryInfo> {
        self.initialize().await?;
        let ToolsListResult { tools } = self.list_tools().await?;
        let mut filtered_tools = Vec::new();
        for tool in tools {
            let mut skip = self.config.exclude.contains(&tool.name);
            if let Some(include) = &self.config.include && !include.contains(&tool.name) {
                skip = true;
            }
            if skip {
                debug!("mcp server '{}': ignored tool '{}'", self.config.name, tool.name);
            } else {
                debug!("mcp server '{}': discovered tool '{}'", self.config.name, tool.name);
                filtered_tools.push(tool);
            }
        }
        Ok(McpDiscoveryInfo {
            tools: filtered_tools,
        })
    }

    async fn call_tool(
        &self,
        name: impl Into<String>,
        arguments: impl Into<Value>,
        timeout: Duration,
    ) -> AnyResult<ResponseBody> {
        let mut params = Map::new();
        params.insert("name".to_owned(), Value::String(name.into()));
        params.insert("arguments".to_owned(), arguments.into());
        let response = self.request(TransportRequest {
            method: "tools/call".into(),
            params,
            notification: false,
            timeout,
            retry: false,
        }).await?;
        Ok(response.unwrap())
    }
}

/// Registers MCP servers. Servers will be queries in parallel, but results are
/// processed in the order in which the appear in the configuration file so the
/// results are deterministic.
pub(crate) async fn register_mcp_servers(context: McpContext<'_>) {
    let config = &context.config;
    let tools = &context.tool_registry;
    let servers: Vec<Arc<McpServer>> = config.mcp.server.iter()
        .filter(|config| config.enabled)
        .map(|config| Arc::new(McpServer::from_config(&context, config.clone())))
        .collect();
    let discoveries = join_all(servers.iter().map(|server| server.discover())).await;
    for (server, discovery) in servers.iter().zip(discoveries) {
        match discovery {
            Ok(info) => {
                for def in info.tools {
                    tools.register(Box::new(McpTool::new(Arc::clone(server), def)));
                }
            },
            Err(e) => error!("mcp server '{}': {e}", server.config.name),
        }
    }
}

// TODO: Make tool timeout configurable per-server
const TIMEOUT: Duration = Duration::from_secs(30);

/// Background task that registers tools from configured MCP servers.
#[derive(Debug)]
pub(crate) struct RegisterMcpServers {}

impl RegisterMcpServers {
    pub(crate) fn new() -> Self {
        Self {}
    }
}

impl Task for RegisterMcpServers {
    type Output = ();

    async fn run(self, context: &mut TaskContext) {
        let context = McpContext {
            cwd: context.cwd(),
            config: context.config(),
            tool_registry: context.tool_registry(),
            client: context.client(),
            timeout: TIMEOUT,
            #[cfg(test)]
            mock_transport: context.mock_transport().cloned(),
        };
        register_mcp_servers(context).await
    }
}
