use std::borrow::Cow;

use anyhow::{anyhow, bail};
use diesel::SqliteConnection;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::{Agent, CreatePrompt};
use crate::error::AnyResult;
use crate::interface::ToolOutputContent;
use crate::item::{Item, ItemContent, ToolRenderInfo};
use crate::query::{DataQuery, QueryError, QueryField};
use crate::session::{NewSession, Session};
use crate::task::{Task, TaskContext};
use crate::tools::{
    InterfaceToolOutput, Tool, ToolCallInfo, ToolCreateArgs, ToolRenderer, decode_args,
    encode_output,
};
use crate::ui::render_item::{RenderItem, SystemRenderItem};
use crate::ui::text::truncate_line;

const SESSION_NAME_WIDTH: usize = 120;

const DESCRIPTION: &str = "\
    Prompt a subagent with a task or query. Returns subagent's session ID and \
    response messages. A previously spawned subagent can be prompted again by \
    passing the child_session_id parameter.\
";

#[derive(Debug, Deserialize)]
struct QuerySubagentArgs {
    prompt: String,
    #[serde(default)]
    child_session_id: Option<i32>,
}

#[derive(Debug, Deserialize, Serialize)]
struct QuerySubagentOutput {
    child_session_id: i32,
    prompt_id: i32,
    response: Vec<String>,
}

/// Delegates a task to a subagent running in a child session.
#[derive(Debug)]
pub struct QuerySubagentTool {
    input_schema: Value,
}

impl QuerySubagentTool {
    pub fn new(_args: &ToolCreateArgs) -> Self {
        Self {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "child_session_id": { "type": ["integer", "null"] },
                },
                "required": ["prompt", "child_session_id"],
                "additionalProperties": false,
            }),
        }
    }

    fn child_session(
        &self,
        context: &TaskContext,
        parent_session_id: i32,
        prompt: &str,
        child_session_id: Option<i32>,
    ) -> AnyResult<Session> {
        let mut conn = context.db_connection()?;
        match child_session_id {
            Some(child_session_id) => {
                let child = Session::get_by_id(&mut conn, child_session_id)?
                    .ok_or_else(|| anyhow!("no such session {child_session_id}"))?;
                if child.parent_session_id != Some(parent_session_id) {
                    bail!(
                        "session {child_session_id} is not a child of session \
                        {parent_session_id}",
                    );
                }
                Ok(child)
            }
            None => {
                let line = prompt.trim().lines().next().unwrap_or("");
                let name = truncate_line(SESSION_NAME_WIDTH, line).to_padded_string(0);
                let child = Session::create(&mut conn, NewSession {
                    name: &name,
                    parent_session_id: Some(parent_session_id),
                })?;
                Ok(child)
            }
        }
    }
}

impl DataQuery for QuerySubagentTool {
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

impl Tool for QuerySubagentTool {
    fn name(&self) -> &str {
        "query_subagent"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn renderer(&self) -> &str {
        "query_subagent"
    }

    fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    fn call<'a>(&'a self, info: ToolCallInfo<'a>) -> BoxFuture<'a, AnyResult<Value>> {
        Box::pin(async move {
            let args: QuerySubagentArgs = decode_args(self.name(), info.input())?;
            let agent = info.agent().unwrap();
            let context = info.context();
            let parent_session_id = agent.session().id;

            let child_session = self.child_session(
                context,
                parent_session_id,
                &args.prompt,
                args.child_session_id,
            )?;

            let prompt_id = context
                .subtask(CreatePrompt::new(child_session.id, &args.prompt))
                .await?;

            let subagent = Agent::new(
                child_session.clone(),
                agent.provider().clone(),
                agent.model().clone(),
                args.prompt,
            );
            let result = context.subtask(RunSubagent { agent: subagent }).await;

            let mut response = collect_responses(
                &mut context.db_connection()?,
                child_session.id,
                prompt_id,
            )?;
            if let Err(e) = result {
                response.push(format!("error: {e}"));
            }

            Ok(encode_output(&QuerySubagentOutput {
                child_session_id: child_session.id,
                prompt_id,
                response,
            })?)
        })
    }
}

struct RunSubagent {
    agent: Agent,
}

impl Task for RunSubagent {
    type Output = AnyResult<()>;

    async fn run(self, context: &mut TaskContext) -> AnyResult<()> {
        self.agent.run_loop(context).await
    }
}

fn collect_responses(
    conn: &mut SqliteConnection,
    session_id: i32,
    prompt_id: i32,
) -> AnyResult<Vec<String>> {
    let items = Item::list_by_session(conn, session_id)?;
    let prompt_pos = items
        .iter()
        .position(|item| item.id == prompt_id)
        .ok_or_else(|| anyhow!("prompt item {prompt_id} not found"))?;
    let responses = items[prompt_pos + 1..]
        .iter()
        .filter_map(|item| match &item.content {
            ItemContent::ResponseText(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    Ok(responses)
}

#[derive(Debug)]
pub struct QuerySubagentRenderer;

impl DataQuery for QuerySubagentRenderer {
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

impl ToolRenderer for QuerySubagentRenderer {
    fn name(&self) -> &str {
        "query_subagent"
    }

    fn render_to_ui(&self, _info: &ToolRenderInfo) -> AnyResult<Box<dyn RenderItem>> {
        Ok(Box::new(SystemRenderItem::new("Queried subagent")))
    }

    fn render_to_model(&self, info: &ToolRenderInfo) -> AnyResult<InterfaceToolOutput> {
        let output: QuerySubagentOutput = info.parse_output()?;
        let mut content = vec![ToolOutputContent::Text {
            text: Cow::Owned(format!("Child session ID: {}", output.child_session_id)),
        }];
        if output.response.is_empty() {
            content.push(ToolOutputContent::Text {
                text: Cow::Owned("warning: child returned no response".to_owned()),
            });
        } else {
            content.extend(output.response.into_iter().map(|text| {
                ToolOutputContent::Text { text: Cow::Owned(text) }
            }));
        }
        Ok(InterfaceToolOutput { content })
    }
}
