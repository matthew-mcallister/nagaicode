#![cfg_attr(test, allow(dead_code))]

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::AnyResult;

/// A directory owned by the app; will be mocked during testing.
pub(crate) use crate::cwd::Cwd as AppDir;

const APP_DIR_NAME: &str = "nagaicode";
pub(crate) const CONFIG_FILE_NAME: &str = "config.toml";

fn create_app_dir(base_dir: &Path) -> AnyResult<PathBuf> {
    let dir = base_dir.join(APP_DIR_NAME);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[derive(Debug)]
pub struct Dirs {
    config: AppDir,
    data: AppDir,
    state: AppDir,
    #[allow(dead_code)]
    temp: AppDir,
}

impl Dirs {
    pub fn new() -> AnyResult<Self> {
        get_dirs()
    }

    pub(crate) fn config(&self) -> &Path {
        &self.config
    }

    pub(crate) fn data(&self) -> &Path {
        &self.data
    }

    pub(crate) fn state(&self) -> &Path {
        &self.state
    }

    #[allow(dead_code)]
    pub(crate) fn temp(&self) -> &Path {
        &self.temp
    }
}

#[cfg(not(test))]
fn get_dirs() -> AnyResult<Dirs> {
    use anyhow::anyhow;

    let base = dirs::config_dir().ok_or_else(|| anyhow!("xdg config dir not available"))?;
    let config = create_app_dir(&base)?;

    let base = dirs::data_dir().ok_or_else(|| anyhow!("xdg data dir not available"))?;
    let data = create_app_dir(&base)?;

    let base = dirs::state_dir()
        .or_else(dirs::data_dir)
        .ok_or_else(|| anyhow!("xdg state dir not available"))?;
    let state = create_app_dir(&base)?;

    let base = dirs::runtime_dir().unwrap_or_else(std::env::temp_dir);
    let temp = create_app_dir(&base)?;

    Ok(Dirs {
        config,
        data,
        state,
        temp,
    })
}

// FIXME: This mocking is actually not strict enough, as an AGENTS.md file or
// .agents folder located above the temp dir will get loaded in unit tests.
#[cfg(test)]
fn get_dirs() -> AnyResult<Dirs> {
    Ok(Dirs {
        config: AppDir::new(),
        data: AppDir::new(),
        state: AppDir::new(),
        temp: AppDir::new(),
    })
}

fn default_true() -> bool {
    true
}

fn default_tool_timeout() -> f64 {
    120.0
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Config {
    #[serde(default)]
    pub(crate) agent: AgentConfig,
    #[serde(default)]
    pub(crate) mcp: McpConfig,
}

impl Config {
    pub(crate) fn load(dirs: &Dirs) -> AnyResult<Self> {
        let path = dirs.config().join(CONFIG_FILE_NAME);
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err.into()),
        };
        let config: Self = toml::from_str(&text)?;

        if std::time::Duration::try_from_secs_f64(config.agent.tool_timeout).is_err() {
            anyhow::bail!("agent.tool_timeout must be a finite, non-negative number");
        }

        for (index, server) in config.mcp.server.iter().enumerate() {
            if matches!(server.type_, McpServerConfigType::Stdio) && server.command.is_empty() {
                anyhow::bail!("mcp.server[{index}]: stdio server requires a non-empty `command`");
            }
        }

        Ok(config)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct AgentConfig {
    #[serde(default = "default_true")]
    pub(crate) parallel_tool_calls: bool,
    #[serde(default = "default_tool_timeout")]
    pub(crate) tool_timeout: f64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            parallel_tool_calls: default_true(),
            tool_timeout: default_tool_timeout(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct McpConfig {
    #[serde(rename = "server", default)]
    pub(crate) server: Vec<McpServerConfig>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(crate) enum McpServerConfigType {
    Stdio,
    Http { url: Url },
    #[cfg(test)]
    Mock,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct McpServerConfig {
    pub(crate) name: String,
    #[serde(flatten)]
    pub(crate) type_: McpServerConfigType,
    #[serde(default)]
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) command: Vec<String>,
    #[serde(default)]
    pub(crate) include: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) exclude: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load() {
        let dirs = Dirs::new().unwrap();
        std::fs::write(
            dirs.config().join(CONFIG_FILE_NAME),
            r#"
                [agent]
                parallel_tool_calls = false
                tool_timeout = 1.5

                [[mcp.server]]
                name = "stdio"
                type = "stdio"
                command = ["/usr/bin/mcp-server", "--foo"]
                enabled = true
                include = ["sound"]
                exclude = ["fury"]

                [[mcp.server]]
                name = "http"
                type = "http"
                url = "http://localhost:1234"
            "#
        ).unwrap();

        let config = Config::load(&dirs).unwrap();

        assert!(!config.agent.parallel_tool_calls);
        assert_eq!(config.agent.tool_timeout, 1.5);
        assert_eq!(config.mcp.server.len(), 2);

        let mcp = &config.mcp.server[0];
        let McpServerConfigType::Stdio = mcp.type_ else { panic!() };
        assert_eq!(mcp.name, "stdio");
        assert_eq!(&mcp.command, &["/usr/bin/mcp-server", "--foo"]);
        assert!(mcp.enabled);
        assert_eq!(mcp.include, Some(vec!["sound".to_string()]));
        assert_eq!(mcp.exclude, vec!["fury".to_string()]);

        let mcp = &config.mcp.server[1];
        let McpServerConfigType::Http { url } = &mcp.type_ else { panic!() };
        assert_eq!(mcp.name, "http");
        assert_eq!(url.as_str(), "http://localhost:1234/");
        assert!(!mcp.enabled);
        assert!(mcp.include.is_none());
        assert!(mcp.exclude.is_empty());
    }

    #[test]
    fn test_load_missing_file() {
        let dirs = Dirs::new().unwrap();
        let config = Config::load(&dirs).unwrap();
        assert!(config.agent.parallel_tool_calls);
        assert_eq!(config.agent.tool_timeout, 120.0);
        assert!(config.mcp.server.is_empty());
    }
}
