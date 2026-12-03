use std::borrow::Cow;
use std::path::Path;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::AnyResult;
use crate::interface::ToolOutputContent;
use crate::item::ToolRenderInfo;
use crate::query::{DataQuery, QueryError, QueryField};
use crate::tools::{InterfaceToolOutput, Tool, ToolCallInfo, ToolCreateArgs, ToolRenderer, decode_args, encode_output};
use crate::ui::render_item::{SystemRenderItem, RenderItem};

#[derive(Debug, Deserialize)]
struct WriteArgs {
    filepath: String,
    content: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct WriteOutput {
    created: bool,
    num_bytes: usize,
}

/// Creates or overwrites a text file with the given content.
#[derive(Debug)]
pub struct WriteTool {
    input_schema: Value,
}

impl WriteTool {
    pub fn new(_args: &ToolCreateArgs) -> Self {
        Self {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "filepath": { "type": "string" },
                    "content": { "type": "string" },
                },
                "required": ["filepath", "content"],
                "additionalProperties": false,
            }),
        }
    }
}

impl DataQuery for WriteTool {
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

impl Tool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "Creates or overwrites a text file with the given content."
    }

    fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    fn renderer(&self) -> &str {
        "write"
    }

    fn call<'a>(
        &'a self,
        info: ToolCallInfo<'a>,
    ) -> BoxFuture<'a, AnyResult<Value>> {
        Box::pin(async move {
            let args: WriteArgs = decode_args(self.name(), info.input)?;

            let path = info.cwd.join(&args.filepath);
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let created = !path.exists();
            std::fs::write(&path, &args.content)?;

            Ok(encode_output(&WriteOutput {
                created,
                num_bytes: args.content.len(),
            })?)
        })
    }
}

#[derive(Debug)]
pub struct WriteRenderer;

impl DataQuery for WriteRenderer {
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

impl ToolRenderer for WriteRenderer {
    fn name(&self) -> &str {
        "write"
    }

    fn render_to_ui(&self, info: &ToolRenderInfo) -> AnyResult<Box<dyn RenderItem>> {
        let args: WriteArgs = info.parse_args()?;
        let output: WriteOutput = info.parse_output()?;
        let path = display_path(info.cwd, Path::new(&args.filepath));
        let message = if output.created {
            format!("Created {path}")
        } else {
            format!("Overwrote {path}")
        };
        Ok(Box::new(SystemRenderItem::new(message)))
    }

    fn render_to_model(&self, info: &ToolRenderInfo) -> AnyResult<InterfaceToolOutput> {
        let args: WriteArgs = info.parse_args()?;
        let output: WriteOutput = info.parse_output()?;
        let verb = if output.created { "created" } else { "overwrote" };
        Ok(InterfaceToolOutput {
            content: vec![ToolOutputContent::Text {
                text: Cow::Owned(format!(
                    "{verb} {}\nwrote {} bytes",
                    args.filepath, output.num_bytes
                )),
            }],
        })
    }
}

fn display_path(cwd: &Path, path: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;

    #[tokio::test]
    async fn test_write() {
        let app = App::new().unwrap();
        let tool = WriteTool::new(&app.tool_create_args());
        let path = app.cwd().path().join("a.txt");

        let out = tool
            .call(app.tool_call_info("write", &json!({ "filepath": path.to_string_lossy(), "content": "one\ntwo\n" })))
            .await
            .unwrap();
        assert_eq!(out["created"], json!(true));
        assert_eq!(out["num_bytes"], json!(8));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
    }

    #[tokio::test]
    async fn test_overwrite() {
        let app = App::new().unwrap();
        let tool = WriteTool::new(&app.tool_create_args());
        let path = app.cwd().path().join("a.txt");
        std::fs::write(&path, "original").unwrap();

        let out = tool
            .call(app.tool_call_info("write", &json!({ "filepath": path.to_string_lossy(), "content": "replaced\n" })))
            .await
            .unwrap();
        assert_eq!(out["created"], json!(false));
        assert_eq!(out["num_bytes"], json!(9));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced\n");
    }

    #[tokio::test]
    async fn test_write_creates_parent_dirs() {
        let app = App::new().unwrap();
        let tool = WriteTool::new(&app.tool_create_args());
        let path = app.cwd().path().join("nested").join("dir").join("a.txt");

        let out = tool
            .call(app.tool_call_info("write", &json!({ "filepath": path.to_string_lossy(), "content": "hello" })))
            .await
            .unwrap();
        assert_eq!(out["created"], json!(true));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello");
    }
}
