use std::fs;
use std::path::{Path, PathBuf};

use crate::config::Dirs;
use crate::error::AnyResult;
use crate::session::Session;
use crate::skills::SkillRegistry;

pub(crate) struct SystemPromptContext<'a> {
    pub(crate) session: &'a Session,
    pub(crate) cwd: &'a Path,
    pub(crate) _dirs: &'a Dirs,
    pub(crate) skills: &'a SkillRegistry,
}

pub(crate) fn build_system_prompt(context: SystemPromptContext<'_>) -> AnyResult<Vec<String>> {
    let mut parts = vec![];

    parts.extend(build_harness_info(&context)?);

    if let Some(skills) = context.skills.system_prompt() {
        parts.push(skills);
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Environment};
    use crate::session::NewSession;

    #[test]
    fn test_skills_in_system_prompt() {
        let env = Environment::new().unwrap();
        let dir = env.cwd.path().join(".agents").join("skills");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pdf.md"),
            "\
            ---\n\
            name: pdf-processing\n\
            description: Extracts text from PDF files.\n\
            ---\n\
            \n\
            Use `pdftotext`.\n\
            ",
        ).unwrap();
        let mut app = App::with_environment(env).unwrap();
        let session = Session::create(app.conn(), NewSession {
            name: "test",
            parent_session_id: None,
        }).unwrap();
        let context = app.context();

        let parts = build_system_prompt(SystemPromptContext {
            session: &session,
            cwd: context.cwd(),
            _dirs: context.dirs(),
            skills: context.skill_registry(),
        }).unwrap();

        assert_eq!(
            parts,
            [
                format!(
                    "Harness: nagaicode/{}\n\
                    Current working directory: {}\n",
                    crate::VERSION,
                    context.cwd().display(),
                ),
                "\
                Skills are special instructions or context for particular tools, tasks \
                and more. Use the 'read_skill' tool to view a skill when the description \
                is relevant to your task.\n\
                <<BEGIN SKILLS>>\n\
                name: pdf-processing\n\
                description: Extracts text from PDF files.\n\
                \n\
                <<END SKILLS>>\
                ".to_owned(),
            ],
        );
    }
}
