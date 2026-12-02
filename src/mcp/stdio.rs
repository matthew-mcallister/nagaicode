use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use fnv::FnvHashMap;
use futures::future::BoxFuture;
use log::{debug, error, trace};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::oneshot::{Receiver as OneshotReceiver, Sender as OneshotSender, channel};
use tokio::sync::oneshot::error::RecvError as OneshotRecvError;
use tokio::sync::mpsc::{UnboundedReceiver as Receiver, UnboundedSender as Sender, unbounded_channel};
use tokio::time::Instant;
use tokio::time::error::Elapsed;

use crate::mcp::json_rpc::{Request, Response, ResponseBody};
use crate::mcp::McpContext;
use crate::mcp::transport::{
    Transport, TransportError as TransportError, TransportErrorKind, TransportRequest,
};

#[derive(Debug)]
pub(crate) enum StdioError {
    PipeError(std::io::Error),
    ProtocolError(serde_json::Error),
    /// Message wasn't sent and can be retried
    NotSent,
    Terminated,
}

impl From<std::io::Error> for StdioError {
    fn from(value: std::io::Error) -> Self {
        Self::PipeError(value)
    }
}

impl From<serde_json::Error> for StdioError {
    fn from(value: serde_json::Error) -> Self {
        Self::ProtocolError(value)
    }
}

impl From<StdioError> for TransportError {
    fn from(value: StdioError) -> Self {
        match value {
            StdioError::PipeError(e) => Self::new(TransportErrorKind::ConnectionError).with_source(e),
            StdioError::ProtocolError(e) => Self::new(TransportErrorKind::ProtocolError).with_source(e),
            StdioError::NotSent => Self::new(TransportErrorKind::ConnectionError),
            StdioError::Terminated => Self::new(TransportErrorKind::Terminated),
        }
    }
}

type ResponseMessage = Result<ResponseBody, StdioError>;

/// Maximum number of times we will retry a pipe failure (dead process)
/// before we treat the failure as unrecoverable.
const MAX_PIPE_FAILS: usize = 3;

#[derive(Debug)]
enum Message {
    Notification {
        request: Request,
    },
    Opened {
        request: Request,
        response_channel: OneshotSender<ResponseMessage>,
    },
    // We rely on clients reporting their own disconnections to avoid timer
    // bookkeeping in the event loop.
    Closed {
        id: u64,
    },
}

// TODO: Add a Drop impl which spawns a bg task to send sigkill/sigterm after
// a timeout. Same for HTTP servers.
#[derive(Debug)]
struct Process {
    inner: Child,
    stdout: BufReader<ChildStdout>,
    stdin: BufWriter<ChildStdin>,
}

impl Process {
    fn is_alive(&mut self) -> bool {
        matches!(self.inner.try_wait(), Ok(None))
    }
}

fn build_command(cwd: &Path, args: &[String]) -> Command {
    let mut command = Command::new(&args[0]);
    command.args(&args[1..])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .current_dir(cwd)
        .kill_on_drop(true);
    command
}

/// Manages MCP stdio process lifetime and serves both requests and responses.
#[derive(Debug)]
struct StdioEventLoop {
    /// Name used in error messages
    name: String,
    command: Command,
    process: Option<Process>,
    request_channel: Receiver<Message>,
    response_channels: FnvHashMap<u64, OneshotSender<ResponseMessage>>,
}

impl StdioEventLoop {
    fn new(name: String, command: Command) -> (Self, Sender<Message>) {
        let (sender, request_channel) = unbounded_channel::<Message>();
        let ev = Self {
            name,
            command,
            process: None,
            request_channel,
            response_channels: Default::default(),
        };
        (ev, sender)
    }

    // TODO: Pipe stderr and log when resetting
    async fn spawn(&mut self) -> std::io::Result<()> {
        trace!("mcp server '{}': running {:?}", self.name, self.command);
        if self.process.is_none() {
            let mut child = self.command.spawn()?;
            self.process = Some(Process {
                stdin: BufWriter::new(child.stdin.take().unwrap()),
                stdout: BufReader::new(child.stdout.take().unwrap()),
                inner: child,
            });
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.process = None;
        self.response_channels.clear();
    }

    fn is_process_alive(&mut self) -> bool {
        self.process.as_mut().map_or(false, |proc| proc.is_alive())
    }

    async fn run(mut self) {
        'outer: loop {
            for _ in 0..MAX_PIPE_FAILS {
                match self.attempt_select().await {
                    Ok(_) => continue 'outer, // Reset pipe fail counter
                    Err(StdioError::PipeError(e)) => {
                        error!("mcp server '{}': {}", self.name, e);
                    },
                    Err(StdioError::ProtocolError(e)) => {
                        error!("mcp server '{}': {}", self.name, e);
                    },
                    Err(StdioError::NotSent) => {
                        debug!("mcp server '{}': dead subprocess, requests not sent", self.name);
                    }
                    Err(StdioError::Terminated) => {
                        debug!("mcp server '{}': shutting down", self.name);
                        return;
                    }
                }
                self.reset();
            }
            error!("mcp server '{}': aborting after {} consecutive failures", self.name, MAX_PIPE_FAILS);
            return;
        }
    }

    // Returns `Ok(())` after successfully receiving a response.
    async fn attempt_select(&mut self) -> Result<(), StdioError> {
        self.spawn().await?;
        let mut line = String::new();
        loop {
            if !self.is_process_alive() {
                return Err(StdioError::PipeError(std::io::ErrorKind::BrokenPipe.into()));
            }
            tokio::select! {
                res = self.process.as_mut().unwrap().stdout.read_line(&mut line) => {
                    res?;
                    if line.is_empty() { continue; }
                    self.handle_response(&line).await?;
                    line.clear();
                    return Ok(());
                },
                message = self.request_channel.recv() => {
                    // If None, channel is permanently closed
                    let message = message.ok_or(StdioError::Terminated)?;
                    self.handle_message(message).await?;
                },
            }
        }
    }

    async fn handle_message(&mut self, message: Message) -> Result<(), StdioError> {
        match message {
            Message::Notification { request } => {
                if self.is_process_alive() {
                    self.forward_request(&request).await?;
                } else {
                    return Err(StdioError::NotSent);
                }
            }
            Message::Opened { request, response_channel } => {
                let Some(id) = request.id.as_ref().and_then(|id| id.as_u64()) else { return Ok(()) };
                if self.is_process_alive() {
                    self.response_channels.insert(id, response_channel);
                    self.forward_request(&request).await?;
                } else {
                    let _ = response_channel.send(Err(StdioError::NotSent));
                    return Err(StdioError::NotSent);
                }
            }
            Message::Closed { id } => {
                self.response_channels.remove(&id);
            }
        }
        Ok(())
    }

    async fn forward_request(&mut self, request: &Request) -> std::io::Result<()> {
        trace!("mcp server '{}': sending message: {}", self.name, serde_json::to_string(request).unwrap());
        let mut bytes = serde_json::to_vec(&request).unwrap();
        bytes.push('\n' as u8);
        let stdin = &mut self.process.as_mut().unwrap().stdin;
        stdin.write_all(&bytes).await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn handle_response(&mut self, line: &str) -> std::io::Result<()> {
        assert!(!line.is_empty());
        trace!("mcp server '{}': received message: {}", self.name, line);
        let response: Response = serde_json::from_str(line)?;
        if let Some(id) = response.id.as_ref().and_then(|id| id.as_u64())
            && let Some(channel) = self.response_channels.remove(&id)
        {
            let _ = channel.send(Ok(response.body));
        }
        Ok(())
    }
}

// TODO maybe: Exponential backoff + jitter
#[derive(Debug)]
struct StdioConnection {
    expire_at: Instant,
    send: Option<Sender<Message>>,
    request: Request,
    retry: bool,
}

impl Drop for StdioConnection {
    fn drop(&mut self) {
        // We only send a connection close message when dropping if the channel
        // is still open and we haven't received a response.
        if let Some(send) = self.send.take()
            && let Some(id) = self.request.id.as_ref()
        {
            let _ = send.send(Message::Closed { id: id.as_u64().unwrap() });
        }
    }
}

impl StdioConnection {
    fn new(
        send: Sender<Message>,
        request: Request,
        timeout: Duration,
        retry: bool,
    ) -> Self {
        Self {
            expire_at: Instant::now() + timeout,
            request,
            send: Some(send),
            retry,
        }
    }

    // Sends a message without any channel to receive a response.
    fn send(&mut self) -> Result<(), TransportError> {
        let message = Message::Notification { request: self.request.clone() };
        let res = self.send.as_mut().unwrap().send(message);
        match res {
            Ok(()) => Ok(()),
            Err(_) => Err(TransportErrorKind::Terminated.into()),
        }
    }

    // Opens a response channel and sends a message.
    fn open(&mut self) -> Result<OneshotReceiver<ResponseMessage>, TransportError> {
        let (response_send, response_recv) = channel();
        let message = Message::Opened {
            request: self.request.clone(),
            response_channel: response_send,
        };
        let res = self.send.as_mut().unwrap().send(message);
        match res {
            Ok(()) => Ok(response_recv),
            // Other end of pipe is closed, no more requests can be sent
            Err(_) => Err(TransportErrorKind::Terminated.into()),
        }
    }

    async fn recv(mut self) -> Result<ResponseBody, TransportError> {
        while Instant::now() < self.expire_at {
            let mut recv = self.open()?;
            let timeout = self.expire_at - Instant::now();
            let res: Result<Result<Result<ResponseBody, StdioError>, OneshotRecvError>, Elapsed>
                = tokio::time::timeout(timeout, &mut recv).await;

            match res {
                Ok(Ok(Ok(response))) => {
                    self.send.take(); // Prevent redundant close message from being sent;
                                      // event loop already closes channel after response
                    return Ok(response);
                }
                Ok(Ok(Err(e @ StdioError::PipeError(_))))
                | Ok(Ok(Err(e @ StdioError::ProtocolError(_)))) => {
                    if self.retry {
                        continue;
                    } else {
                        return Err(e.into());
                    }
                }
                Ok(Ok(Err(StdioError::NotSent))) => continue, // Always retry
                Ok(Ok(Err(e @ StdioError::Terminated))) => return Err(e.into()), // Always fail
                Ok(Err(_recv_error)) => return Err(TransportErrorKind::ConnectionError.into()), // Server restarted
                Err(_timeout) => return Err(TransportErrorKind::Timeout.into()),
            }
        }
        Err(TransportErrorKind::Timeout.into())
    }
}

#[derive(Debug)]
pub(crate) struct StdioTransport {
    sender: Sender<Message>,
    request_id: AtomicU64,
}

impl StdioTransport {
    pub(crate) fn new(
        context: &McpContext<'_>,
        name: String,
        command: &[String],
    ) -> Self {
        let command = build_command(context.cwd, &command);
        let (event_loop, sender) = StdioEventLoop::new(name, command);
        tokio::task::spawn(event_loop.run());
        Self {
            sender,
            request_id: AtomicU64::new(1),
        }
    }

    fn next_id(&self) -> u64 {
        self.request_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl Transport for StdioTransport {
    fn request(
        &self,
        request: TransportRequest,
    ) -> BoxFuture<'static, Result<Option<ResponseBody>, TransportError>> {
        let notification = request.notification;
        let jrpc_request = Request {
            method: request.method,
            params: request.params,
            id: Some(self.next_id().into()),
        };
        let mut cxn = StdioConnection::new(
            self.sender.clone(),
            jrpc_request,
            request.timeout,
            request.retry,
        );
        Box::pin(async move {
            if notification {
                cxn.send()?;
                Ok(None)
            } else {
                Ok(Some(cxn.recv().await?))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use serde_json::json;

    use crate::config::{AgentConfig, Config, McpConfig, McpServerConfig, McpServerConfigType};
    use crate::cwd::Cwd;
    use crate::item::ToolOutput;
    use crate::mcp::json_rpc::ResponseBody;
    use crate::mcp::{McpContext, McpServer, register_mcp_servers};
    use crate::request::DefaultClient;
    use crate::testing::toy_mcp_bin;
    use crate::tools::{ToolCallInfo, ToolCreateArgs, ToolRegistry};

    fn server_command() -> Vec<String> {
        vec![toy_mcp_bin().to_owned(), "stdio".to_owned()]
    }

    fn toy_server() -> McpServer {
        let config = Config::default();
        let client = DefaultClient::default();
        let tool_registry = ToolRegistry::new(&ToolCreateArgs);
        let context = McpContext {
            cwd: Path::new(env!("CARGO_MANIFEST_DIR")),
            config: &config,
            tool_registry: &tool_registry,
            client: &client,
            timeout: Duration::from_secs(3),
            tool_timeout: Duration::from_secs(3),
        };
        McpServer::from_config(&context, McpServerConfig {
            name: "toy_mcp".to_owned(),
            type_: McpServerConfigType::Stdio,
            enabled: true,
            command: server_command(),
            include: None,
            exclude: Vec::new(),
        })
    }

    async fn register_tools(cwd: &Path) -> ToolRegistry {
        let config = Config {
            agent: AgentConfig::default(),
            mcp: McpConfig {
                server: vec![McpServerConfig {
                    name: "toy_mcp".to_owned(),
                    type_: McpServerConfigType::Stdio,
                    enabled: true,
                    command: server_command(),
                    include: None,
                    exclude: Vec::new(),
                }],
            },
        };
        let tool_registry = ToolRegistry::new(&ToolCreateArgs);
        register_mcp_servers(McpContext {
            cwd,
            config: &config,
            tool_registry: &tool_registry,
            client: &Default::default(),
            timeout: Duration::from_secs(3),
            tool_timeout: Duration::from_secs(3),
        }).await;
        tool_registry
    }

    #[tokio::test]
    async fn test_tools_list() {
        let server = toy_server();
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
        let server = toy_server();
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

        let e = server.call_tool("abort", json!({}), timeout).await.unwrap_err();
        assert_eq!(e.to_string(), "lost connection to mcp server");
    }

    #[tokio::test]
    async fn test_timeout() {
        let server = toy_server();
        let timeout = Duration::from_millis(200);
        let e = server.call_tool("stall", json!({}), timeout).await.unwrap_err();
        assert_eq!(e.to_string(), "mcp request timed out");
    }

    #[tokio::test]
    async fn test_mcp_tool() {
        let cwd_owned = Cwd::new();
        let cwd: &Path = &*cwd_owned;
        let tool_registry = register_tools(cwd).await;

        let client = DefaultClient::default();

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
