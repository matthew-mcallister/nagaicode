use std::borrow::Cow;

use anyhow::anyhow;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::error::AnyResult;
use crate::interface::ToolOutputContent;
use crate::item::ToolRenderInfo;
use crate::query::{DataQuery, QueryError, QueryField};
use crate::shell;
use crate::tools::{InterfaceToolOutput, Tool, ToolCallInfo, ToolCreateArgs, ToolRenderer};
use crate::ui::markdown::ResumePoint;
use crate::ui::render_item::RenderItem;
use crate::ui::style::{Style, Theme};
use crate::ui::styled_string::StyledString;
use crate::ui::text::{Row, SPACES, ellipsize, wrap_line_naive};

/// Runs shell commands on the host system.
#[derive(Debug)]
pub struct ShTool {
    input_schema: Value,
}

#[cfg(not(windows))]
const DESCRIPTION: &str =
    "Run a shell command on the host system. Equivalent to `sh -c 'command'`.";
#[cfg(windows)]
const DESCRIPTION: &str =
    "Run a shell command on the host system. Equivalent to `powershell -C 'command'`.";

impl ShTool {
    pub fn new(_args: &ToolCreateArgs) -> Self {
        Self {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                },
                "required": ["command"],
                "additionalProperties": false,
            }),
        }
    }
}

impl DataQuery for ShTool {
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

impl Tool for ShTool {
    fn name(&self) -> &str {
        "sh"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    fn renderer(&self) -> &str {
        "sh"
    }

    fn call<'a>(
        &'a self,
        info: ToolCallInfo<'a>,
    ) -> BoxFuture<'a, AnyResult<Value>> {
        Box::pin(async move {
            let input = info.input;
            let cmd = input
                .get("command")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("invalid arguments for 'sh': expected {{\"command\": \"...\"}}"))?;
            let output = shell::command(cmd)
                .current_dir(info.cwd)
                .output()
                .await
                .map_err(|e| anyhow!("failed to run '{}': {e}", shell::program()))?;
            let return_code = output.status.code().unwrap_or(-1);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            Ok(json!({
                "stdout": stdout,
                "stderr": stderr,
                "return_code": return_code,
            }))
        })
    }
}

#[derive(Debug)]
pub struct ShRenderer;

impl DataQuery for ShRenderer {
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

impl ToolRenderer for ShRenderer {
    fn name(&self) -> &str {
        "sh"
    }

    fn render_to_ui(&self, info: &ToolRenderInfo) -> AnyResult<Box<dyn RenderItem>> {
        Ok(Box::new(ShRenderItem::from_output(info.args, info.output)?))
    }

    fn render_to_model(&self, info: &ToolRenderInfo) -> AnyResult<InterfaceToolOutput> {
        let output = info.output;
        let stdout = output.get("stdout").and_then(Value::as_str).unwrap_or("");
        let stderr = output.get("stderr").and_then(Value::as_str).unwrap_or("");
        let return_code = output.get("return_code").and_then(Value::as_i64).unwrap_or(-1);
        let mut contents = Vec::new();
        if !stdout.is_empty() {
            contents.push(ToolOutputContent::Text {
                text: Cow::Owned(format!("stdout:\n{stdout}")),
            });
        }
        if !stderr.is_empty() {
            contents.push(ToolOutputContent::Text {
                text: Cow::Owned(format!("stderr:\n{stderr}")),
            });
        }
        contents.push(ToolOutputContent::Text {
            text: Cow::Owned(format!("return code: {return_code}")),
        });
        Ok(InterfaceToolOutput { content: contents })
    }
}

/// Renders shell call output
#[derive(Debug)]
pub struct ShRenderItem {
    cmd_line: String,
    stdout: String,
    stderr: String,
}

impl ShRenderItem {
    fn from_output(input: &Value, output: &Value) -> AnyResult<Self> {
        let cmd_line = input
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid tool input"))?
            .to_owned();
        let stdout = output
            .get("stdout")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid tool output"))?
            .to_owned();
        let stderr = output
            .get("stderr")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid tool output"))?
            .to_owned();
        Ok(Self { cmd_line, stdout, stderr })
    }
}

impl DataQuery for ShRenderItem {
    fn query_field<'a>(&'a self, field: &str) -> Result<QueryField<'a>, QueryError> {
        match field {
            "" => Ok(QueryField::Value(json!({
                "type": self.query("/type")?,
                "cmd_line": self.query("/cmd_line")?,
                "stdout": self.query("/stdout")?,
                "stderr": self.query("/stderr")?,
            }))),
            "type" => Ok(QueryField::Value(json!("sh"))),
            "cmd_line" => Ok(QueryField::Value(self.cmd_line.clone().into())),
            "stdout" => Ok(QueryField::Value(self.stdout.clone().into())),
            "stderr" => Ok(QueryField::Value(self.stderr.clone().into())),
            _ => Err(QueryError::InvalidField(field.to_string())),
        }
    }
}

impl RenderItem for ShRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        _resume_point: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        let rows = render_sh_output(theme, width, &self.cmd_line, &self.stdout, &self.stderr);
        (rows, Default::default())
    }
}

const PADDING: usize = 2;
const MAX_ROWS: usize = 11;

fn render_sh_output(
    theme: &Theme,
    width: usize,
    cmd_line: &str,
    stdout: &str,
    stderr: &str,
) -> Vec<StyledString> {
    if width < 8 {
        return vec![];
    }

    let output = if stdout.is_empty() { stderr } else { stdout };

    let style = Style::new(theme.text_base, theme.bg_prompt);
    let ellipsis_style = Style::new(theme.text_subtle, theme.bg_prompt);

    let mut padding = StyledString::new(style, width);
    padding.push(&SPACES[..width], width);

    let inner_width = width - 2 * PADDING;

    let mut rows = vec![padding.clone()];

    let push_rows = |rows: &mut Vec<StyledString>, new_rows: &[Row]| {
        for row in new_rows {
            let mut s = StyledString::new(style, 2 * row.graphemes.len());
            s.push(&SPACES[..PADDING], PADDING);
            for g in &row.graphemes {
                s.push(g.formatted(), g.width as usize);
            }
            s.pad_to_width(width - PADDING);
            s.push(&SPACES[..PADDING], PADDING);
            rows.push(s);
        }
    };

    // Command line
    let prompt = format!("$ {cmd_line}");
    let cmd_rows: Vec<Row> = prompt
        .lines()
        .flat_map(|line| wrap_line_naive(inner_width, line))
        .collect();
    push_rows(&mut rows, &cmd_rows);

    // Output
    if !output.is_empty() {
        let (head, tail) = ellipsize(inner_width, MAX_ROWS, output);
        push_rows(&mut rows, &head);
        if let Some(tail) = tail {
            let mut s = StyledString::new(ellipsis_style, width);
            s.push(&SPACES[..PADDING], PADDING);
            s.push("...", 3);
            s.push(&SPACES[..inner_width - 3], inner_width - 3);
            s.push(&SPACES[..PADDING], PADDING);
            rows.push(s);
            push_rows(&mut rows, &tail);
        }
    }

    rows.push(padding);
    rows
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::app::App;
    use crate::query::QueryError;
    use crate::testing::normalize;
    use crate::ui::canvas::render_canvas;
    use crate::ui::style::THEME_DARK;

    fn render(width: usize, input: &Value, output: &Value) -> AnyResult<String> {
        let info = ToolRenderInfo { tool_name: "sh", cwd: Path::new(""), args: input, output };
        let item = ShRenderer.render_to_ui(&info)?;
        let (mut lines, _) = item.render(&THEME_DARK, width, Default::default());
        Ok(render_canvas(&mut lines[..]))
    }

    #[test]
    fn test_sh_render_item_query() {
        let item = ShRenderItem {
            cmd_line: "echo hi".into(),
            stdout: "hello\n".into(),
            stderr: "".into(),
        };
        let expected = json!({
            "type": "sh",
            "cmd_line": "echo hi",
            "stdout": "hello\n",
            "stderr": "",
        });
        assert_eq!(item.query("/").unwrap(), expected);
        assert_eq!(item.query("/type").unwrap(), json!("sh"));
        assert_eq!(item.query("/cmd_line").unwrap(), json!("echo hi"));
        assert_eq!(item.query("/stdout").unwrap(), json!("hello\n"));
        assert_eq!(item.query("/stderr").unwrap(), json!(""));
        assert!(matches!(item.query("/missing"), Err(QueryError::InvalidField(_))));
    }

    #[test]
    fn test_sh_renderer() {
        let theme = &THEME_DARK;
        let style = Style::new(theme.text_base, theme.bg_prompt);
        let ok_output = || json!({"stdout": "", "stderr": "", "return_code": 0});

        let output = json!({"stdout": "hello\n", "stderr": "", "return_code": 0});
        assert_eq!(
            render(14, &json!({"command": "echo hi"}), &output).unwrap(),
            format!(
                "{style}              \n{style}  $ echo hi   \n{style}  hello       \n{style}              "
            )
        );
        let output = json!({"stdout": "hi\n", "stderr": "", "return_code": 0});
        assert_eq!(
            render(14, &json!({"command": "echo hello world"}), &output).unwrap(),
            format!(
                "{style}              \n{style}  $ echo hel  \n{style}  lo world    \n{style}  hi          \n{style}              "
            )
        );

        // Long stdout is ellipsized; the final row is filled to the full width
        let ellipsis_style = Style::new(theme.text_subtle, theme.bg_prompt);
        let output = json!({"stdout": "x".repeat(120), "stderr": "", "return_code": 0});
        let line = || format!("{style}  xxxxxxxxxx  ");
        assert_eq!(
            render(14, &json!({"command": "echo hi"}), &output).unwrap(),
            [
                format!("{style}              "),
                format!("{style}  $ echo hi   "),
                line(), line(), line(), line(), line(),
                format!("{ellipsis_style}  ...         "),
                line(), line(), line(), line(), line(),
                format!("{style}              "),
            ].join("\n")
        );

        assert_eq!(
            render(7, &json!({"command": "echo hi"}), &output).unwrap(),
            ""
        );

        assert!(render(14, &json!({}), &ok_output()).is_err());
        assert!(render(14, &json!({"command": "echo hi"}), &json!({})).is_err());
        assert!(render(14, &json!({"command": "echo hi"}), &json!({"stdout": "hi"})).is_err());
    }

    #[test]
    fn test_sh_render_stderr_fallback() {
        let theme = &THEME_DARK;
        let style = Style::new(theme.text_base, theme.bg_prompt);

        // stdout is empty, so stderr is rendered instead
        let output = json!({"stdout": "", "stderr": "oops\n", "return_code": 1});
        assert_eq!(
            render(14, &json!({"command": "false"}), &output).unwrap(),
            format!("{style}              \n{style}  $ false     \n{style}  oops        \n{style}              "),
        );

        // stdout wins when both streams have content
        let output = json!({"stdout": "hi\n", "stderr": "oops\n", "return_code": 0});
        assert_eq!(
            render(14, &json!({"command": "false"}), &output).unwrap(),
            format!("{style}              \n{style}  $ false     \n{style}  hi          \n{style}              "),
        );
    }

    #[test]
    fn test_sh_render_no_output() {
        let theme = &THEME_DARK;
        let style = Style::new(theme.text_base, theme.bg_prompt);
        let output = json!({"stdout": "", "stderr": "", "return_code": 0});

        // Neither stream has content, so only the command line is rendered
        assert_eq!(
            render(14, &json!({"command": "echo hi"}), &output).unwrap(),
            format!("{style}              \n{style}  $ echo hi   \n{style}              "),
        );
        assert_eq!(
            render(14, &json!({"command": "echo a\necho b"}), &output).unwrap(),
            format!("{style}              \n{style}  $ echo a    \n{style}  echo b      \n{style}              "),
        );
    }

    #[test]
    fn test_sh_render_multiline_command() {
        let theme = &THEME_DARK;
        let style = Style::new(theme.text_base, theme.bg_prompt);
        let output = json!({"stdout": "hi\n", "stderr": "", "return_code": 0});
        assert_eq!(
            render(14, &json!({"command": "echo a\necho b"}), &output).unwrap(),
            format!("{style}              \n{style}  $ echo a    \n{style}  echo b      \n{style}  hi          \n{style}              "),
        );
    }

    #[tokio::test]
    async fn test_sh_tool() {
        let app = App::new().unwrap();
        let dir = Arc::clone(app.cwd());
        let tool = ShTool::new(&app.tool_create_args());

        assert_eq!(tool.name(), "sh");
        assert_eq!(
            tool.input_schema(),
            &json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"],
                "additionalProperties": false,
            })
        );

        assert!(tool.call(app.tool_call_info("sh", &json!({}))).await.is_err());
        assert!(tool.call(app.tool_call_info("sh", &json!({"command": 123}))).await.is_err());

        let out = tool.call(app.tool_call_info("sh", &json!({"command": "echo hello"}))).await.unwrap();
        assert_eq!(out["stderr"], json!(""));
        assert_eq!(out["return_code"], json!(0));
        assert_eq!(normalize(out["stdout"].as_str().unwrap()), "hello\n");

        let out = tool.call(app.tool_call_info("sh", &json!({"command": "no_such_command_xyz"}))).await.unwrap();
        assert_ne!(out["return_code"], json!(0));
        assert!(!out["stderr"].as_str().unwrap().is_empty());

        // Commands run within the tool's cwd.
        let out = tool.call(app.tool_call_info("sh", &json!({"command": "echo hi > out.txt"}))).await.unwrap();
        assert_eq!(out["return_code"], json!(0));
        assert!(dir.path().join("out.txt").exists());

        let input = json!({});
        let output = json!({"stdout": "hi", "stderr": "", "return_code": 0});
        let info = ToolRenderInfo { tool_name: "sh", cwd: &dir, args: &input, output: &output };
        let result = ShRenderer.render_to_model(&info).unwrap();
        assert_eq!(
            result.content,
            vec![
                ToolOutputContent::Text { text: Cow::Owned("stdout:\nhi".into()) },
                ToolOutputContent::Text { text: Cow::Owned("return code: 0".into()) },
            ]
        );
    }
}
