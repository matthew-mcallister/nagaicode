use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Dirs;
use crate::error::AnyResult;
use crate::session::Session;

pub(crate) struct SystemPromptContext<'a> {
    pub(crate) session: &'a Session,
    pub(crate) cwd: &'a Path,
    pub(crate) _dirs: &'a Dirs,
}

pub(crate) fn build_system_prompt(context: SystemPromptContext<'_>) -> AnyResult<Vec<String>> {
    let mut parts = vec![];

    parts.extend(build_harness_info(&context)?);

    for path in find_agents_md(context.cwd)? {
        let content = fs::read_to_string(&path)?;
        parts.push(agents_md_template(&path, &content));
    }

    Ok(parts)
}

pub(crate) const SUBAGENT_PROMPT: &str = "\
    You are running as a subagent in a child session. Your responses \
    are returned to the agent that spawned you, not shown directly to \
    the user. Focus on the given task and make your final response \
    complete and self-contained. Do not ask the user questions.\
";

pub(crate) fn build_harness_info(context: &SystemPromptContext<'_>) -> AnyResult<Vec<String>> {
    let mut parts = vec![];

    parts.push(format!(
        "Harness: nagaicode/{}\n\
        Current working directory: {}\n",
        crate::VERSION,
        context.cwd.display(),
    ));
    if context.session.is_subsession() {
        parts.push(SUBAGENT_PROMPT.to_owned());
    }

    Ok(parts)
}

fn find_agents_md(cwd: &Path) -> AnyResult<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut dir = Some(cwd);
    while let Some(current) = dir {
        let path = current.join("AGENTS.md");
        if path.is_file() {
            paths.push(fs::canonicalize(&path)?);
        }
        dir = current.parent();
    }
    Ok(paths)
}

fn agents_md_template(path: &Path, content: &str) -> String {
    format!("Instructions from {}:\n{}", path.display(), content)
}
