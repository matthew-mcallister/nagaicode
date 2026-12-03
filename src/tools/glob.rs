use std::borrow::Cow;
use std::path::Path;

use anyhow::anyhow;
use futures::future::BoxFuture;
use nglob::walker::tokio::glob;
use nglob::{GlobConfig, Pattern};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::AnyResult;
use crate::interface::ToolOutputContent;
use crate::item::ToolRenderInfo;
use crate::query::{DataQuery, QueryError, QueryField};
use crate::tools::{InterfaceToolOutput, Tool, ToolCallInfo, ToolCreateArgs, ToolRenderer, decode_args, encode_output};
use crate::ui::render_item::{SystemRenderItem, RenderItem};

#[derive(Debug, Deserialize)]
struct GlobArgs {
    pattern: String,
    #[serde(rename = "match")]
    match_type: GlobMatch,
    max_results: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GlobMatch {
    Files,
    Directories,
    All,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum GlobResult {
    Path(String),
    Error(String),
}

#[derive(Debug, Deserialize, Serialize)]
struct GlobOutput {
    results: Vec<GlobResult>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

/// Searches for files and directories using glob patterns.
#[derive(Debug)]
pub struct GlobTool {
    input_schema: Value,
}

impl GlobTool {
    pub fn new(_args: &ToolCreateArgs) -> Self {
        Self {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "match": { "type": "string", "enum": ["files", "directories", "all"] },
                    "max_results": { "type": "integer", "minimum": 1 },
                },
                "required": ["pattern", "match", "max_results"],
                "additionalProperties": false,
            }),
        }
    }
}

impl DataQuery for GlobTool {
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

impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Searches for files using glob syntax:\n\
        - `\\`: escape character\n\
        - `{a,b,c}`: alternatives\n\
        - `?`: match any one character\n\
        - `*`: match zero or more characters except path separators\n\
        - `**` match zero or more characters, including path separators"
    }

    fn input_schema(&self) -> &Value {
        &self.input_schema
    }

    fn renderer(&self) -> &str {
        "glob"
    }

    fn call<'a>(
        &'a self,
        info: ToolCallInfo<'a>,
    ) -> BoxFuture<'a, AnyResult<Value>> {
        Box::pin(async move {
            let args: GlobArgs = decode_args(self.name(), info.input)?;

            let config = match args.match_type {
                GlobMatch::Files => GlobConfig::new()
                    .with_match_files(true)
                    .with_match_directories(false)
                    .with_match_other(true),
                GlobMatch::Directories => GlobConfig::new()
                    .with_match_files(false)
                    .with_match_directories(true)
                    .with_match_other(false),
                GlobMatch::All => GlobConfig::new()
                    .with_match_files(true)
                    .with_match_directories(true)
                    .with_match_other(true),
            };

            let pattern = &args.pattern;
            let rooted = if Path::new(pattern).is_absolute() {
                pattern.to_owned()
            } else {
                let mut cwd = info.cwd.to_string_lossy().to_string();
                if !cwd.ends_with(std::path::MAIN_SEPARATOR) {
                    cwd.push(std::path::MAIN_SEPARATOR);
                }
                let mut rooted = escape_glob(&cwd);
                rooted.push_str(pattern);
                rooted
            };
            let compiled = Pattern::compile(&rooted)
                .map_err(|e| anyhow!("invalid glob pattern '{pattern}': {e}"))?;

            let result = glob(&config, &compiled).await;
            let mut results = Vec::with_capacity(result.results().len());
            for entry in result.results() {
                match entry {
                    Ok(entry) => {
                        let path = display_path(info.cwd, &entry.path);
                        if path.is_empty() {
                            continue;
                        }
                        results.push(GlobResult::Path(path));
                    }
                    Err(e) => results.push(GlobResult::Error(e.to_string())),
                }
            }

            let truncated = results.len() > args.max_results as usize;
            results.truncate(args.max_results as usize);

            Ok(encode_output(&GlobOutput { results, truncated })?)
        })
    }
}

#[derive(Debug)]
pub struct GlobRenderer;

impl DataQuery for GlobRenderer {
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

impl ToolRenderer for GlobRenderer {
    fn name(&self) -> &str {
        "glob"
    }

    fn render_to_ui(&self, info: &ToolRenderInfo) -> AnyResult<Box<dyn RenderItem>> {
        let args: GlobArgs = info.parse_args()?;
        let output: GlobOutput = info.parse_output()?;
        let num_results = output.results.len();
        Ok(Box::new(SystemRenderItem::new(format!(
            "Glob {} ({} result{})",
            args.pattern,
            num_results,
            if num_results == 1 { "" } else { "s" },
        ))))
    }

    // Output looks like this:
    // ```
    // file1.txt
    // file2.txt
    // error: Error 1
    // dir1/
    // dir2/
    // dir3/file3.txt
    // error: Error 2
    // truncated at 7 results
    // ```
    fn render_to_model(&self, info: &ToolRenderInfo) -> AnyResult<InterfaceToolOutput> {
        let args: GlobArgs = info.parse_args()?;
        let output: GlobOutput = info.parse_output()?;
        let mut lines = Vec::with_capacity(output.results.len() + 1);
        for entry in &output.results {
            match entry {
                GlobResult::Path(path) => lines.push(path.clone()),
                GlobResult::Error(error) => lines.push(format!("error: {error}")),
            }
        }
        if output.truncated {
            lines.push(format!("truncated at {} results", args.max_results));
        }
        Ok(InterfaceToolOutput {
            content: vec![ToolOutputContent::Text { text: Cow::Owned(lines.join("\n")) }],
        })
    }
}

/// Escapes glob metacharacters in a literal path.
fn escape_glob(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '?' | '*' | '{' | '}' | ',') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Strips `cwd` from a matched path, preserving nglob's trailing separator on
/// directories. Paths outside `cwd` are returned unchanged.
fn display_path(cwd: &Path, path: &str) -> String {
    let is_dir = path.ends_with(std::path::MAIN_SEPARATOR);
    match Path::new(path).strip_prefix(cwd) {
        Ok(rel) => {
            let mut s = rel.display().to_string();
            if is_dir && !s.is_empty() {
                s.push(std::path::MAIN_SEPARATOR);
            }
            s
        }
        Err(_) => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::app::App;
    use crate::cwd::Cwd;

    fn write(dir: &Cwd, name: &str) {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
    }

    async fn glob_paths(app: &App, tool: &GlobTool, match_type: &str) -> Vec<String> {
        let out = tool
            .call(app.tool_call_info(
                "glob",
                &json!({ "pattern": "**", "match": match_type, "max_results": 100 }),
            ))
            .await
            .unwrap();
        let mut paths: Vec<String> = out["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["path"].as_str().unwrap().to_owned())
            .collect();
        paths.iter_mut().for_each(|p| *p = p.replace('\\', "/"));
        paths.sort();
        paths
    }

    #[tokio::test]
    async fn test_glob() {
        let app = App::new().unwrap();
        let dir = Arc::clone(app.cwd());
        write(&dir, "a.txt");
        write(&dir, "src/b.jpg");
        write(&dir, "src/c.txt");
        let tool = GlobTool::new(&app.tool_create_args());

        assert_eq!(
            glob_paths(&app, &tool, "files").await,
            ["a.txt", "src/b.jpg", "src/c.txt"]
        );
        assert_eq!(glob_paths(&app, &tool, "directories").await, ["src/"]);
        assert_eq!(
            glob_paths(&app, &tool, "all").await,
            ["a.txt", "src/", "src/b.jpg", "src/c.txt"]
        );
    }
}

