use std::borrow::Cow;

use anyhow::anyhow;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::AnyResult;
use crate::interface::ToolOutputContent;
use crate::item::ToolRenderInfo;
use crate::query::{DataQuery, QueryError, QueryField};
use crate::tools::{InterfaceToolOutput, Tool, ToolCallInfo, ToolCreateArgs, ToolRenderer, decode_args, encode_output};
use crate::ui::render_item::{RenderItem, SystemRenderItem};

#[derive(Debug, Deserialize)]
struct ReadSkillArgs {
    name: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct ReadSkillOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    content: String,
}

/// Reads a skill file.
#[derive(Debug)]
pub struct ReadSkillTool {
    input_schema: Value,
}

impl ReadSkillTool {
    pub fn new(_args: &ToolCreateArgs) -> Self {
        Self {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                },
                "required": ["name"],
                "additionalProperties": false,
            }),
        }
    }
}

impl DataQuery for ReadSkillTool {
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

impl Tool for ReadSkillTool {
    fn name(&self) -> &str {
        "read_skill"
    }

    fn description(&self) -> &str {
        "Reads a skill file."
    }

    fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    fn renderer(&self) -> &str {
        "read_skill"
    }

    fn call<'a>(
        &'a self,
        info: ToolCallInfo<'a>,
    ) -> BoxFuture<'a, AnyResult<Value>> {
        Box::pin(async move {
            let args: ReadSkillArgs = decode_args(self.name(), info.input())?;
            let skill = info.context()
                .skill_registry()
                .get(&args.name)
                .ok_or_else(|| anyhow!("no such skill: '{}'", args.name))?;
            encode_output(&ReadSkillOutput {
                path: skill.path.as_deref().map(|path| path.display().to_string()),
                content: skill.body.clone(),
            })
        })
    }
}

#[derive(Debug)]
pub struct ReadSkillRenderer;

impl DataQuery for ReadSkillRenderer {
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

impl ToolRenderer for ReadSkillRenderer {
    fn name(&self) -> &str {
        "read_skill"
    }

    fn render_to_ui(&self, info: &ToolRenderInfo) -> AnyResult<Box<dyn RenderItem>> {
        let args: ReadSkillArgs = info.parse_args()?;
        Ok(Box::new(SystemRenderItem::new(format!("Read skill {}", args.name))))
    }

    fn render_to_model(&self, info: &ToolRenderInfo) -> AnyResult<InterfaceToolOutput> {
        let output: ReadSkillOutput = info.parse_output()?;
        let mut content = Vec::with_capacity(2);
        if let Some(path) = &output.path {
            content.push(ToolOutputContent::Text {
                text: Cow::Owned(format!(
                    "Loaded from {path}\n\
                    Filepaths in skill are relative to this location."
                )),
            });
        }
        content.push(ToolOutputContent::Text {
            text: Cow::Owned(output.content),
        });
        Ok(InterfaceToolOutput { content })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::app::{App, Environment};

    const SKILL: &str = "\
---\n\
name: pdf-processing\n\
description: Extracts text from PDF files.\n\
---\n\
\n\
# PDF processing\n\
\n\
Use `pdftotext`.\n\
";

    #[tokio::test]
    async fn test_read_skill() {
        let env = Environment::new().unwrap();
        let path = env.cwd.path().join(".agents").join("skills").join("skill.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, SKILL).unwrap();
        let app = App::with_environment(env).unwrap();

        let out = app.call_tool("read_skill", &json!({ "name": "pdf-processing" }))
            .await
            .into_result()
            .unwrap();
        assert_eq!(out["path"], json!(path.to_str().unwrap()));
        assert_eq!(out["content"], json!("# PDF processing\n\nUse `pdftotext`."));
    }

    #[tokio::test]
    async fn test_read_skill_missing() {
        let app = App::new().unwrap();
        let err = app.call_tool("read_skill", &json!({ "name": "missing" }))
            .await
            .into_result()
            .unwrap_err();
        assert_eq!(err.to_string(), "no such skill: 'missing'");
    }

    #[test]
    fn test_render_to_model() {
        let args = json!({ "name": "pdf-processing" });
        let cwd = Path::new("");

        let output = json!({
            "path": "/skills/pdf-processing/SKILL.md",
            "content": "# PDF processing\n",
        });
        let info = ToolRenderInfo { tool_name: "read_skill", cwd, args: &args, output: &output };
        let result = ReadSkillRenderer.render_to_model(&info).unwrap();
        assert_eq!(
            result.content,
            vec![
                ToolOutputContent::Text {
                    text: Cow::Owned("\
                        Loaded from /skills/pdf-processing/SKILL.md\n\
                        Filepaths in skill are relative to this location.\
                    ".to_owned()),
                },
                ToolOutputContent::Text {
                    text: Cow::Owned("# PDF processing\n".to_owned()),
                },
            ],
        );

        let output = json!({ "content": "# PDF processing\n" });
        let info = ToolRenderInfo { tool_name: "read_skill", cwd, args: &args, output: &output };
        let result = ReadSkillRenderer.render_to_model(&info).unwrap();
        assert_eq!(
            result.content,
            vec![
                ToolOutputContent::Text {
                    text: Cow::Owned("# PDF processing\n".to_owned()),
                },
            ],
        );
    }
}
