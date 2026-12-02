use std::borrow::Cow;
use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::error::AnyResult;
use crate::interface::ToolOutputContent;
use crate::item::ToolRenderInfo;
use crate::query::{DataQuery, QueryError, QueryField};
use crate::tools::read::display_path;
use crate::tools::{InterfaceToolOutput, Tool, ToolCallInfo, ToolCreateArgs, ToolRenderer};
use crate::ui::render_item::{RenderItem, SystemRenderItem};

const MAX_IMAGE_MB: u64 = 20;
const MAX_IMAGE_BYTES: u64 = MAX_IMAGE_MB * 1024 * 1024;

const SUPPORTED_MIME_TYPES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
];

/// Reads an image file and passes it to the model.
#[derive(Debug)]
pub struct ReadImageTool {
    input_schema: Value,
}

impl ReadImageTool {
    pub fn new(_args: &ToolCreateArgs) -> Self {
        Self {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "filepath": { "type": "string" },
                },
                "required": ["filepath"],
                "additionalProperties": false,
            }),
        }
    }
}

impl DataQuery for ReadImageTool {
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

impl Tool for ReadImageTool {
    fn name(&self) -> &str {
        "read_image"
    }

    fn description(&self) -> &str {
        "Reads an image file and passes it to the model. Supported formats \
        are PNG, JPEG, and WEBP, up to 20 mb."
    }

    fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    fn renderer(&self) -> &str {
        "read_image"
    }

    fn call<'a>(
        &'a self,
        info: ToolCallInfo<'a>,
    ) -> BoxFuture<'a, AnyResult<Value>> {
        Box::pin(async move {
            let filepath = info
                .input
                .get("filepath")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("arguments don't match schema"))?;
            let path = info.cwd.join(filepath);

            let len = fs::metadata(&path)?.len();
            if len > MAX_IMAGE_BYTES {
                bail!(
                    "image too large: {:.1} mb (max {} mb)",
                    len as f64 / (1024.0 * 1024.0),
                    MAX_IMAGE_MB,
                );
            }

            let content = fs::read(&path)?;
            let ty = infer::get(&content)
                .ok_or_else(|| anyhow!("not an image: '{filepath}'"))?;
            let mime = ty.mime_type();
            if !SUPPORTED_MIME_TYPES.contains(&mime) {
                bail!("unsupported image type '{}': '{filepath}'", mime);
            }
            let data = STANDARD.encode(&content);

            Ok(json!({
                "url": format!("data:{mime};base64,{data}"),
            }))
        })
    }
}

#[derive(Debug)]
pub struct ReadImageRenderer;

impl DataQuery for ReadImageRenderer {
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

impl ToolRenderer for ReadImageRenderer {
    fn name(&self) -> &str {
        "read_image"
    }

    fn render_to_ui(&self, info: &ToolRenderInfo) -> AnyResult<Box<dyn RenderItem>> {
        let filepath = info
            .args
            .get("filepath")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid tool input"))?;
        let path = display_path(info.cwd, Path::new(filepath));
        Ok(Box::new(SystemRenderItem::new(format!("Read image '{path}'"))))
    }

    fn render_to_model(&self, info: &ToolRenderInfo) -> AnyResult<InterfaceToolOutput> {
        let url = info
            .output
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("invalid tool output"))?;
        Ok(InterfaceToolOutput {
            content: vec![ToolOutputContent::Image {
                url: Cow::Owned(url.to_owned()),
            }],
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::app::App;
    use crate::cwd::Cwd;

    /// 1x1 transparent PNG.
    const PNG_BASE64: &str = "\
        iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8Dw\
        HwAFAAH/q842iQAAAABJRU5ErkJggg==";

    /// 1x1 GIF, used as an image type we don't support.
    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";

    fn write(dir: &Cwd, name: &str, contents: impl AsRef<[u8]>) -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn test_read_image() {
        let app = App::new().unwrap();
        let dir = Arc::clone(app.cwd());
        let tool = ReadImageTool::new(&app.tool_create_args());

        assert_eq!(tool.name(), "read_image");
        assert_eq!(
            tool.input_schema(),
            &json!({
                "type": "object",
                "properties": {
                    "filepath": { "type": "string" },
                },
                "required": ["filepath"],
                "additionalProperties": false,
            })
        );

        let png = STANDARD.decode(PNG_BASE64).unwrap();
        let path = write(&dir, "a.png", &png);
        let out = tool.call(app.tool_call_info("read_image", &json!({ "filepath": path })))
            .await
            .unwrap();
        assert_eq!(out["url"], json!(format!("data:image/png;base64,{PNG_BASE64}")));

        // Missing arguments and unreadable files are errors.
        assert!(tool.call(app.tool_call_info("read_image", &json!({}))).await.is_err());
        assert!(tool.call(app.tool_call_info("read_image", &json!({ "filepath": dir.path().join("missing.png") }))).await.is_err());
    }

    #[tokio::test]
    async fn test_read_image_not_an_image() {
        let app = App::new().unwrap();
        let dir = Arc::clone(app.cwd());
        let tool = ReadImageTool::new(&app.tool_create_args());

        let path = write(&dir, "a.txt", "hello\n");
        let error = tool
            .call(app.tool_call_info("read_image", &json!({ "filepath": path })))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not an image"), "{error}");
    }

    #[tokio::test]
    async fn test_read_image_unsupported_type() {
        let app = App::new().unwrap();
        let dir = Arc::clone(app.cwd());
        let tool = ReadImageTool::new(&app.tool_create_args());

        let path = write(&dir, "a.gif", GIF);
        let error = tool
            .call(app.tool_call_info("read_image", &json!({ "filepath": path })))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("unsupported image type 'image/gif'"),
            "{error}",
        );
    }

    #[test]
    fn test_render_image() {
        let app = App::new().unwrap();
        let args = json!({ "filepath": "a.png" });
        let output = json!({ "url": format!("data:image/png;base64,{PNG_BASE64}") });
        let info = ToolRenderInfo {
            tool_name: "read_image",
            cwd: app.cwd(),
            args: &args,
            output: &output,
        };

        let ui = ReadImageRenderer.render_to_ui(&info).unwrap();
        assert_eq!(ui.query("/type").unwrap(), json!("help"));
        assert_eq!(ui.query("/value").unwrap(), json!("Read image 'a.png'"));

        let model = ReadImageRenderer.render_to_model(&info).unwrap();
        assert_eq!(
            model.content,
            vec![ToolOutputContent::Image {
                url: Cow::Owned(output["url"].as_str().unwrap().to_owned()),
            }],
        );
    }
}
