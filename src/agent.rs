use futures::future::join_all;

use crate::app::AppEvent;
use crate::error::AnyResult;
use crate::item::Item;
use crate::model::Model;
use crate::provider::Provider;
use crate::session::Session;
use crate::task::{Task, TaskContext};
pub(crate) use self::create_prompt::CreatePrompt;
use self::execute_tool_call::ExecuteToolCall;
use self::stream_response::StreamResponse;

mod create_prompt;
mod execute_tool_call;
mod stream_response;

/// Context which is passed down to tool calls and other subtasks.
#[derive(Debug)]
pub(crate) struct AgentContext {
    session: Session,
    provider: Provider,
    model: Model,
}

impl AgentContext {
    pub(crate) fn new(session: Session, provider: Provider, model: Model) -> Self {
        Self { session, provider, model }
    }

    pub(crate) fn session(&self) -> &Session {
        &self.session
    }

    pub(crate) fn provider(&self) -> &Provider {
        &self.provider
    }

    pub(crate) fn model(&self) -> &Model {
        &self.model
    }
}

pub struct Agent {
    pub session: Session,
    pub provider: Provider,
    pub model: Model,
    pub prompt: String,
}

impl Agent {
    pub fn new(
        session: Session,
        provider: Provider,
        model: Model,
        prompt: String,
    ) -> Self {
        Self {
            session,
            provider,
            model,
            prompt,
        }
    }

    pub fn context(&self) -> AgentContext {
        AgentContext {
            session: self.session.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
        }
    }

    /// Adds the prompt to the session, then runs the model/tool loop.
    async fn process(self, context: &mut TaskContext) -> AnyResult<()> {
        context
            .subtask(CreatePrompt::new(self.session.id, &self.prompt))
            .await?;
        self.run_loop(context).await
    }

    /// Runs the model/tool loop until the model stops requesting tools.
    pub(crate) async fn run_loop(self, context: &mut TaskContext) -> AnyResult<()> {
        let mut turn_id = None;
        loop {
            let (next_turn_id, response_id) = context
                .subtask(StreamResponse::new(
                    self.session.clone(),
                    self.provider.clone(),
                    self.model.clone(),
                    turn_id,
                ))
                .await?;
            turn_id = Some(next_turn_id);

            let tool_calls =
                Item::tool_calls_by_response(&mut context.db_connection()?, response_id)?;
            if tool_calls.is_empty() {
                return Ok(());
            }

            if context.config().agent.parallel_tool_calls {
                let results = join_all(
                    tool_calls
                        .into_iter()
                        .map(|tool_call| {
                            context.subtask(ExecuteToolCall::new(tool_call, Some(self.context())))
                        }),
                )
                .await;
                for result in results {
                    result?;
                }
            } else {
                for tool_call in tool_calls {
                    context.subtask(ExecuteToolCall::new(tool_call, Some(self.context()))).await?;
                }
            }
        }
    }
}

impl Task for Agent {
    type Output = ();

    async fn run(self, context: &mut TaskContext) {
        if let Err(e) = self.process(context).await {
            log::error!("agent task failed: {e}");
            context.send(AppEvent::ErrorMessage(e.to_string()));
        }
    }
}
