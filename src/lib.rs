pub mod agent;
pub mod app;
pub mod arena;
pub mod command;
pub mod command_history;
pub mod config;
pub mod cwd;
pub mod db;
pub mod error;
pub mod interface;
pub mod item;
pub mod json_rpc;
pub mod logging;
pub(crate) mod mcp;
pub mod model;
pub mod provider;
pub mod query;
pub mod request;
pub mod schema;
pub mod session;
pub mod settings;
pub mod shell;
pub mod system_prompt;
pub mod task;
pub mod terminal;
#[cfg(test)]
pub mod testing;
pub mod tools;
pub mod ui;
mod util;

#[cfg(test)]
mod tests;

#[macro_export]
macro_rules! try_nested {
    ($expr:expr) => {
        match $expr {
            Ok(Some(x)) => x,
            Ok(None) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
}

macro_rules! version { () => { env!("CARGO_PKG_VERSION") } }
pub(crate) use version;

pub const VERSION: &str = version!();

/// Returns a command line equivalent to `cargo run --bin toy_mcp`.
pub const fn toy_mcp_command() -> &'static [&'static str] {
    &[
        env!("CARGO"), "run", "-m", env!("CARGO_MANIFEST_PATH"), "-q", "--bin", "toy_mcp",
    ]
}
