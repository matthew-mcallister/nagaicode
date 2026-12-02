use std::hash::Hasher;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

use fnv::FnvHasher;
use futures::future::BoxFuture;
use hyper::Method;
use log::{error, trace};
use reqwest::Request;
use serde_json::Map;
use tokio::process::Command;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::mcp::json_rpc::{Request as JsonRpcRequest, Response as JsonRpcResponse, ResponseBody};
use crate::mcp::McpContext;
use crate::mcp::transport::{
    Transport, TransportError as TransportError, TransportErrorKind, TransportRequest,
};
use crate::request::{Client, DefaultClient, Response};

const MAX_HEALTHCHECK_FAILS: usize = 3;
const HEALTHCHECK_INTERVAL: Duration = Duration::from_secs(60);

fn build_command(cwd: &Path, args: &[String]) -> Command {
    let mut command = Command::new(&args[0]);
    command.args(&args[1..])
        .current_dir(cwd)
        .kill_on_drop(true);
    command
}

#[derive(Debug)]
struct McpClient {
    name: String,
    client: DefaultClient,
    url: Url,
    dead: AtomicBool,
}

impl McpClient {
    async fn do_request(
        &self,
        request: &mut JsonRpcRequest,
        timeout: Duration,
        notification: bool,
    ) -> Result<Option<JsonRpcResponse>, TransportError> {
        if self.dead.load(Ordering::Acquire) {
            return Err(TransportErrorKind::Terminated.into())
        }
        if !notification {
            request.id = Some(Uuid::new_v4().to_string().into());
        }
        let body = serde_json::to_string(&request).unwrap();
        let mut request = Request::new(Method::POST, self.url.clone());
        *request.body_mut() = Some(body.into());
        *request.timeout_mut() = Some(timeout);
        let response = Response::error_for_status(Client::execute(&self.client, request).await?)?;
        if !notification {
            let response: JsonRpcResponse = Response::json(response).await?;
            Ok(Some(response))
        } else {
            Ok(None)
        }
    }
    
    /// Make a request to the MCP server.
    /// 
    /// If `retry` is true, then the request will be retried with
    /// backoff until the timeout is reached, even if the request fails.
    async fn request(
        &self,
        request: TransportRequest,
    ) -> Result<Option<ResponseBody>, TransportError> {
        let mut hasher = FnvHasher::with_key(1); // FIXME
        let TransportRequest { method, params, notification, timeout, retry } = request;
        let deadline = Instant::now() + timeout;
        let mut request = JsonRpcRequest {
            method,
            params,
            id: None,
        };
        for i in 0.. {
            let now = Instant::now();
            if now > deadline {
                return Err(TransportErrorKind::Timeout.into());
            }
            let timeout = deadline - now;
            let res = self.do_request(&mut request, timeout, notification).await;
            match res {
                Ok(res) => return Ok(res.map(|res| res.body)),
                Err(e) => {
                    error!("mcp server '{}': {e}", self.name);
                    if e.kind() == TransportErrorKind::Timeout {
                        return Err(e);
                    }
                    if retry {
                        // Sleep with random exponential backoff
                        let now = Instant::now();
                        let max_time = 1 << i;
                        hasher.write_u64(i);
                        let sleep_time = hasher.finish() as f64 % max_time as f64;
                        let sleep_time = Duration::from_secs_f64(sleep_time).min(deadline - now);
                        tokio::time::sleep(sleep_time).await;
                        continue;
                    } else {
                        return Err(e);
                    }
                }
            }
        }
        unreachable!()
    }
}

#[derive(Debug)]
struct HttpServiceLoop {
    name: String,
    command: Command,
    healthcheck_interval: Duration,
    consecutive_failures: usize,
    client: Arc<McpClient>,
    cancel: CancellationToken,
}

impl HttpServiceLoop {
    fn new(
        name: String,
        command: Command,
        client: Arc<McpClient>,
        healthcheck_interval: Duration,
    ) -> Self {
        Self {
            name,
            command,
            healthcheck_interval,
            consecutive_failures: 0,
            client,
            cancel: CancellationToken::new(),
        }
    }

    async fn healthcheck(&mut self) -> Result<!, TransportError> {
        loop {
            let deadline = Instant::now() + self.healthcheck_interval;
            self.client.request(TransportRequest {
                method: "server/discover".into(),
                params: Map::new(),
                notification: false,
                timeout: self.healthcheck_interval,
                retry: true,
            }).await?;
            self.consecutive_failures = 0;
            tokio::time::sleep(deadline - Instant::now()).await;
        }
    }

    async fn try_select(&mut self) -> Result<!, TransportError> {
        trace!("mcp server '{}': running {:?}", self.name, self.command);
        let mut child = self.command.spawn()?;
        tokio::select! {
            res = self.healthcheck() => res,
            res = child.wait() => {
                let mut e = TransportError::new(TransportErrorKind::Terminated);
                if let Err(source) = res {
                    e = e.with_source(source);
                }
                Err(e)
            },
        }
    }

    async fn run(mut self) {
        let cancel = std::mem::take(&mut self.cancel);
        cancel.run_until_cancelled(async move {
            loop {
                let Err(e) = self.try_select().await;
                error!("mcp server '{}': {}", self.name, e);
                self.consecutive_failures += 1;
                if self.consecutive_failures >= MAX_HEALTHCHECK_FAILS {
                    error!("mcp server '{}': aborting after {} consecutive failures", self.name, MAX_HEALTHCHECK_FAILS);
                    self.client.dead.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }).await;
    }
}

#[derive(Debug)]
pub(crate) struct HttpTransport {
    client: Arc<McpClient>,
    service_loop_cancel: Option<CancellationToken>,
}

impl Drop for HttpTransport {
    fn drop(&mut self) {
        if let Some(c) = &self.service_loop_cancel { c.cancel(); }
    }
}

impl HttpTransport {
    pub(crate) fn new(
        context: &McpContext<'_>,
        name: String,
        url: Url,
        command: &[String],
    ) -> Self {
        let client = Arc::new(McpClient {
            name,
            client: context.client.clone(),
            url,
            dead: Default::default(),
        });
        let service_loop_cancel = if !command.is_empty() {
            let command = build_command(context.cwd, command);
            let service_loop = HttpServiceLoop::new(
                client.name.clone(),
                command,
                Arc::clone(&client),
                HEALTHCHECK_INTERVAL,
            );
            let cancel = service_loop.cancel.clone();
            tokio::task::spawn(service_loop.run());
            Some(cancel)
        } else { None };
        Self {
            client,
            service_loop_cancel,
        }
    }
}

impl Transport for HttpTransport {
    fn request(
        &self,
        request: TransportRequest,
    ) -> BoxFuture<'static, Result<Option<ResponseBody>, TransportError>> {
        let client = self.client.clone();
        Box::pin(async move { client.request(request).await })
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};
    use std::path::Path;
    use std::time::Duration;

    use serde_json::json;
    use url::Url;

    use crate::config::{AgentConfig, Config, McpConfig, McpServerConfig, McpServerConfigType};
    use crate::cwd::Cwd;
    use crate::item::ToolOutput;
    use crate::mcp::json_rpc::ResponseBody;
    use crate::mcp::{McpContext, McpServer, register_mcp_servers};
    use crate::request::DefaultClient;
    use crate::testing::toy_mcp_bin;
    use crate::tools::{ToolCallInfo, ToolCreateArgs, ToolRegistry};

    fn free_port() -> u16 {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn server_command(port: u16) -> Vec<String> {
        vec![toy_mcp_bin().to_owned(), "http".to_owned(), port.to_string()]
    }

    fn toy_server_config() -> McpServerConfig {
        let port = free_port();
        McpServerConfig {
            name: "toy_mcp".to_owned(),
            type_: McpServerConfigType::Http {
                url: Url::parse(&format!("http://127.0.0.1:{port}/mcp")).unwrap(),
            },
            enabled: true,
            command: server_command(port),
            include: None,
            exclude: Vec::new(),
        }
    }

    async fn toy_server() -> McpServer {
        let config = Config::default();
        let client = DefaultClient::real();
        let tool_registry = ToolRegistry::new(&ToolCreateArgs);
        let context = McpContext {
            cwd: Path::new(env!("CARGO_MANIFEST_DIR")),
            config: &config,
            tool_registry: &tool_registry,
            client: &client,
            timeout: Duration::from_secs(3),
            tool_timeout: Duration::from_secs(3),
        };
        let server = McpServer::from_config(&context, toy_server_config());
        server.list_tools().await.unwrap();
        server
    }

    async fn register_tools(cwd: &Path) -> ToolRegistry {
        let config = Config {
            agent: AgentConfig::default(),
            mcp: McpConfig {
                server: vec![toy_server_config()],
            },
        };
        let tool_registry = ToolRegistry::new(&ToolCreateArgs);
        let client = DefaultClient::real();
        register_mcp_servers(McpContext {
            cwd,
            config: &config,
            tool_registry: &tool_registry,
            client: &client,
            timeout: Duration::from_secs(3),
            tool_timeout: Duration::from_secs(3),
        }).await;
        tool_registry
    }

    #[tokio::test]
    async fn test_tools_list() {
        let server = toy_server().await;
        let result = server.list_tools().await.unwrap();
        let mut names: Vec<_> = result.tools.iter().map(|tool| tool.name.as_str()).collect();
        names.sort();
        assert_eq!(
            names,
            ["abort", "abort_flaky", "echo", "error", "panic", "stall", "timestamp"],
        );
    }

    #[tokio::test]
    async fn test_call_tool() {
        let server = toy_server().await;
        let timeout = Duration::from_secs(5);

        let response = server
            .call_tool("echo", json!({ "foo": "bar" }), timeout)
            .await
            .unwrap();
        let ResponseBody::Result(result) = response else {
            panic!("unexpected response: {response:?}");
        };
        assert_eq!(result["structuredContent"], json!({ "foo": "bar" }));

        let response = server
            .call_tool("error", json!({ "code": -32000, "message": "boom" }), timeout)
            .await
            .unwrap();
        let ResponseBody::Error(error) = response else {
            panic!("unexpected response: {response:?}");
        };
        assert_eq!(error.code, -32000);
        assert_eq!(error.message, "boom");

        assert!(server.call_tool("abort", json!({}), timeout).await.is_err());
    }

    #[tokio::test]
    async fn test_mcp_tool() {
        let cwd_owned = Cwd::new();
        let cwd: &Path = &*cwd_owned;
        let tool_registry = register_tools(cwd).await;

        let client = DefaultClient::real();

        let echo_input = json!({ "foo": "bar" });
        let completion = tool_registry.call(ToolCallInfo {
            session_id: 1,
            cwd,
            client: &client,
            tool_name: "echo",
            input: &echo_input,
        }).await;
        let value = match completion.output {
            ToolOutput::Completed { value } => value,
            output => panic!("unexpected output: {output:?}"),
        };
        assert_eq!(value["structuredContent"], json!({ "foo": "bar" }));

        let error_input = json!({ "code": -32000, "message": "boom" });
        let completion = tool_registry.call(ToolCallInfo {
            session_id: 1,
            cwd,
            client: &client,
            tool_name: "error",
            input: &error_input,
        }).await;
        let error = match completion.output {
            ToolOutput::Failed { error } => error,
            output => panic!("unexpected output: {output:?}"),
        };
        assert_eq!(error, "code -32000: boom");
    }
}
