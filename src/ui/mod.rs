// TODO maybe: write a diffing system that compares each row with the row from
// the previous draw and only redraws the portions which changed.

use std::sync::Arc;

use crate::cwd::Cwd;
use crate::tools::ToolRegistry;

pub mod canvas;
pub mod chat;
pub mod command_editor;
pub mod component;
pub mod input_box;
pub mod history;
pub mod history_view;
pub mod markdown;
pub mod markup_string;
pub mod padded;
pub mod render_item;
pub mod scroll_bar;
pub mod stacked_view;
pub mod style;
pub mod styled_string;
pub mod text;

pub use component::Component;

/// Shared state threaded down to UI components.
// TODO: Rename to UiCreateArgs
#[derive(Clone, Debug)]
pub struct UiContext {
    tools: Arc<ToolRegistry>,
    cwd: Arc<Cwd>,
}

impl UiContext {
    /// Creates a context sharing the given tool registry.
    pub fn new(tools: Arc<ToolRegistry>, cwd: Arc<Cwd>) -> Self {
        Self { tools, cwd }
    }

    /// Returns the tool registry.
    pub fn tools(&self) -> &Arc<ToolRegistry> {
        &self.tools
    }

    /// Returns the current working directory.
    pub fn cwd(&self) -> &Arc<Cwd> {
        &self.cwd
    }
}
