use std::fs;
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use fnv::FnvHashMap;
use log::warn;
use serde::Deserialize;

use crate::config::Dirs;
use crate::error::AnyResult;

const DELIMITER: &str = "---";
const SKILL_FILE_NAME: &str = "SKILL.md";
const MAX_DEPTH: usize = 10;
const SKILL_BASE_DIRS: [&str; 2] = [".agents", ".claude"];
const SKILL_SUBDIRS: [&str; 2] = ["skills", "skill"];

const NAME_MAX_LEN: usize = 64;
const DESCRIPTION_MAX_LEN: usize = 1024;

pub(crate) const SKILLS_PROMPT_INTRO: &str = "\
    Skills are special instructions or context for particular tools, tasks \
    and more. Use the 'read_skill' tool to view a skill when the description \
    is relevant to your task.\
";

fn validate_name(name: &str) -> AnyResult<()> {
    if name.is_empty() {
        anyhow::bail!("name must not be empty");
    }
    if name.chars().count() > NAME_MAX_LEN {
        anyhow::bail!("name must be at most {NAME_MAX_LEN} characters");
    }
    Ok(())
}

fn validate_description(description: &str) -> AnyResult<()> {
    if description.is_empty() {
        anyhow::bail!("description must not be empty");
    }
    if description.chars().count() > DESCRIPTION_MAX_LEN {
        anyhow::bail!("description must be at most {DESCRIPTION_MAX_LEN} characters");
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) body: String,
    pub(crate) path: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Frontmatter {
    name: String,
    description: String,
}

impl Skill {
    pub(crate) fn load(path: &Path) -> AnyResult<Self> {
        let text = fs::read_to_string(path)?;
        let mut skill = Self::parse(&text)
            .map_err(|e| anyhow!("failed to load skill '{}': {e}", path.display()))?;
        skill.path = Some(path.to_owned());
        Ok(skill)
    }

    fn parse(text: &str) -> AnyResult<Self> {
        let text = text.replace("\r\n", "\n");
        let (frontmatter, body) = split_frontmatter(&text)?;
        let Frontmatter { name, description } = serde_saphyr::from_str(frontmatter)
            .map_err(|e| anyhow!("invalid frontmatter: {e}"))?;
        validate_name(&name)?;
        validate_description(&description)?;
        Ok(Self {
            name,
            description,
            body: body.trim().to_owned(),
            path: None,
        })
    }
}

/// Separate frontmatter from the rest of the doc. Does not parse the full
/// markdown file.
fn split_frontmatter(text: &str) -> AnyResult<(&str, &str)> {
    let rest = text
        .strip_prefix(DELIMITER)
        .and_then(|rest| rest.strip_prefix('\n'))
        .ok_or_else(|| anyhow!("missing frontmatter; file must start with `---`"))?;

    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == DELIMITER {
            let frontmatter = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return Ok((frontmatter, body));
        }
        offset += line.len();
    }

    anyhow::bail!("unterminated frontmatter; missing closing `---`")
}

#[derive(Debug, Default)]
pub(crate) struct SkillRegistry {
    skills: FnvHashMap<String, Skill>,
}

pub(crate) struct SkillsContext<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) dirs: &'a Dirs,
}

impl SkillRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    pub(crate) fn system_prompt(&self) -> Option<String> {
        if self.skills.is_empty() {
            return None;
        }

        let mut skills: Vec<&Skill> = self.skills.values().collect();
        skills.sort_by(|a, b| a.name.cmp(&b.name));

        let mut prompt = String::new();
        prompt.push_str(SKILLS_PROMPT_INTRO);
        prompt.push('\n');
        prompt.push_str("<<BEGIN SKILLS>>\n");
        for (i, skill) in skills.iter().enumerate() {
            if i > 0 {
                prompt.push('\n');
            }
            prompt.push_str(&format!(
                "name: {}\ndescription: {}\n",
                skill.name, skill.description,
            ));
        }
        prompt.push('\n');
        prompt.push_str("<<END SKILLS>>");
        Some(prompt)
    }

    pub(crate) fn load(context: &SkillsContext<'_>) -> Self {
        let mut registry = Self::new();

        // Load skills dirs in current dir and all ancestors
        let mut dir = Some(context.cwd);
        while let Some(current) = dir {
            for base in SKILL_BASE_DIRS {
                for name in SKILL_SUBDIRS {
                    registry.load_skill_dir_if_exists(&current.join(base).join(name));
                }
            }
            dir = current.parent();
        }

        // Load global skills from config dir
        for name in SKILL_SUBDIRS {
            registry.load_skill_dir_if_exists(&context.dirs.config().join(name));
        }

        registry
    }

    fn load_skill_dir_if_exists(&mut self, path: &Path) {
        if path.is_dir() {
            self.load_skill_dir(path);
        }
    }

    /// Looks for skill files in a given base directory and recurses into
    /// subdirectories.
    pub(crate) fn load_skill_dir(&mut self, path: &Path) {
        self.scan_skill_dir(path, 0);
    }

    fn scan_skill_dir(&mut self, path: &Path, depth: usize) {
        assert!(depth <= MAX_DEPTH);

        let skill_path = path.join(SKILL_FILE_NAME);
        if skill_path.is_file() {
            self.load_skill_file(&skill_path);
            return;
        }

        let Ok(entries) = fs::read_dir(path)
            .inspect_err(|e| warn!("failed to read skill directory '{}': {e}", path.display()))
            else { return };

        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries {
            let Ok(entry) = entry
                .inspect_err(|e| warn!("failed to read skill directory '{}': {e}", path.display()))
                else { continue };
            if entry.file_name().to_string_lossy().starts_with('.') {
                // Skip hidden files (e.g. swap files, .DS_Store)
                continue;
            }
            let Ok(metadata) = entry.path().metadata()
                .inspect_err(|e| warn!(
                    "failed to read skill directory '{}': file '{}': {e}",
                    path.display(), entry.path().display(),
                ))
                else { continue };
            if metadata.is_dir() {
                dirs.push(entry.path());
            } else if metadata.is_file() {
                files.push(entry.path());
            }
        }

        dirs.sort();
        files.sort();

        if depth >= MAX_DEPTH && !dirs.is_empty() {
            warn!(
                "skill directory depth limit ({MAX_DEPTH}) reached at '{}'; not descending",
                path.display()
            );
        } else {
            for dir in dirs {
                self.scan_skill_dir(&dir, depth + 1);
            }
        }
        for file in files {
            self.load_skill_file(&file);
        }
    }

    fn load_skill_file(&mut self, path: &Path) {
        let Ok(skill) = Skill::load(path).inspect_err(|err| warn!("{err}")) else { return };
        self.register(skill);
    }

    fn register(&mut self, skill: Skill) {
        if let Some(existing) = self.skills.get(&skill.name) {
            warn!(
                "duplicate skill '{}' in {:?}; already loaded from {:?}",
                skill.name, skill.path, existing.path
            );
            return;
        }
        self.skills.insert(skill.name.clone(), skill);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{DESCRIPTION_MAX_LEN, MAX_DEPTH, Skill, SkillRegistry, SkillsContext};
    use crate::config::Dirs;
    use crate::cwd::{Cwd, cwd};

    fn skill_file(text: &str) -> (Cwd, PathBuf) {
        let dir = cwd();
        let path = dir.path().join("SKILL.md");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    fn write_skill(path: &Path, name: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            format!(
                "---\n\
                name: {name}\n\
                description: {name} skill\n\
                ---\n\
                instructions for {name}\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn load_extracts_frontmatter_and_body() {
        let (_dir, path) = skill_file("\
            ---\n\
            name: pdf-processing\n\
            description: Extracts text and tables from PDF files.\n\
            allowed-tools: Read, Bash\n\
            ---\n\
            \n\
            # PDF processing\n\
            \n\
            Use `pdftotext` to extract text.\n\
        ");

        let skill = Skill::load(&path).unwrap();

        assert_eq!(skill.name, "pdf-processing");
        assert_eq!(skill.description, "Extracts text and tables from PDF files.");
        assert_eq!(
            skill.body,
            "# PDF processing\n\nUse `pdftotext` to extract text."
        );
    }

    #[test]
    fn load_rejects_invalid_skills() {
        let oversized_description = format!(
            "---\nname: x\ndescription: {}\n---\n",
            "a".repeat(DESCRIPTION_MAX_LEN + 1)
        );
        let cases = [
            ("no frontmatter\n", "missing frontmatter"),
            ("---\nname: x\n", "unterminated frontmatter"),
            ("---\nname: x\ndescription: y\n", "unterminated frontmatter"),
            ("---\ndescription: y\n---\n", "missing field `name`"),
            ("---\nname: x\n---\n", "missing field `description`"),
            ("---\nname: \"\"\ndescription: y\n---\n", "must not be empty"),
            (oversized_description.as_str(), "must be at most 1024"),
        ];

        for (text, expected) in cases {
            let (_dir, path) = skill_file(text);
            let err = Skill::load(&path).unwrap_err();
            let err = format!("{err:#}");

            assert!(
                err.contains(expected),
                "expected error containing {expected:?}, got: {err}"
            );
        }
    }

    #[test]
    fn load_skill_dir_scans_directories_and_files() {
        let dir = cwd();
        let alpha_path = dir.path().join("alpha").join("SKILL.md");
        let beta_path = dir.path().join("beta").join("nested").join("SKILL.md");
        let gamma_path = dir.path().join("gamma.md");
        write_skill(&alpha_path, "alpha");
        write_skill(&beta_path, "beta");
        write_skill(&gamma_path, "gamma");
        write_skill(&dir.path().join(".hidden").join("SKILL.md"), "hidden");
        fs::write(dir.path().join("notes.txt"), "not a skill\n").unwrap();
        fs::write(dir.path().join(".DS_Store"), "not a skill\n").unwrap();

        let mut registry = SkillRegistry::new();
        registry.load_skill_dir(dir.path());

        let mut names: Vec<_> = registry.skills.keys().map(String::as_str).collect();
        names.sort();
        assert_eq!(names, ["alpha", "beta", "gamma"]);
        assert_eq!(
            registry.skills["alpha"].path.as_deref(),
            Some(alpha_path.as_path())
        );
        assert_eq!(registry.skills["beta"].body, "instructions for beta");
        assert_eq!(
            registry.skills["gamma"].path.as_deref(),
            Some(gamma_path.as_path())
        );
    }

    #[test]
    fn duplicate_skill_names_keep_the_first_loaded() {
        let dir = cwd();
        let first_path = dir.path().join("first").join("SKILL.md");
        let second_path = dir.path().join("second").join("SKILL.md");
        write_skill(&first_path, "duplicate");
        write_skill(&second_path, "duplicate");

        let mut registry = SkillRegistry::new();
        registry.load_skill_dir(dir.path());

        assert_eq!(registry.skills.len(), 1);
        assert_eq!(
            registry.skills["duplicate"].path.as_deref(),
            Some(first_path.as_path())
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_skill_dir_follows_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = cwd();
        write_skill(&dir.path().join("target").join("SKILL.md"), "linked");
        let alias_path = dir.path().join("alias");
        symlink(dir.path().join("target"), &alias_path).unwrap();

        let mut registry = SkillRegistry::new();
        registry.load_skill_dir(dir.path());

        assert_eq!(registry.skills.len(), 1);
        assert_eq!(
            registry.skills["linked"].path.as_deref(),
            Some(alias_path.join("SKILL.md").as_path())
        );
    }

    #[test]
    fn load_skill_dir_stops_recursing_at_max_depth() {
        let dir = cwd();
        let mut at_limit = dir.path().to_owned();
        for i in 0..MAX_DEPTH {
            at_limit.push(format!("d{i}"));
        }
        write_skill(&at_limit.join("SKILL.md"), "at-limit");
        write_skill(&at_limit.join("e").join("SKILL.md"), "past-limit");

        let mut registry = SkillRegistry::new();
        registry.load_skill_dir(dir.path());

        assert_eq!(registry.skills.len(), 1);
        assert!(registry.skills.contains_key("at-limit"));
    }

    #[test]
    fn load_prioritizes_cwd_then_parents_then_config_dir() {
        let root = cwd();
        let project = root.path().join("project");
        let project_shared = project.join(".agents/skills/shared/SKILL.md");
        let parent_shared = root.path().join(".agents/skills/shared/SKILL.md");
        let parent_claude = root.path().join(".claude/skill/parent-claude/SKILL.md");
        let agents_ordered = project.join(".agents/skills/ordered-base/SKILL.md");
        let claude_ordered = project.join(".claude/skills/ordered-base/SKILL.md");
        let skills_ordered = project.join(".agents/skills/ordered-sub/SKILL.md");
        let skill_ordered = project.join(".agents/skill/ordered-sub/SKILL.md");
        write_skill(&project_shared, "shared");
        write_skill(&parent_shared, "shared");
        write_skill(&parent_claude, "parent-claude");
        write_skill(&agents_ordered, "ordered-base");
        write_skill(&claude_ordered, "ordered-base");
        write_skill(&skills_ordered, "ordered-sub");
        write_skill(&skill_ordered, "ordered-sub");

        let dirs = Dirs::new().unwrap();
        write_skill(
            &dirs.config().join("skills/config-skill/SKILL.md"),
            "config-skill",
        );

        let registry = SkillRegistry::load(&SkillsContext {
            cwd: &project,
            dirs: &dirs,
        });

        assert!(registry.skills.contains_key("shared"));
        assert!(registry.skills.contains_key("parent-claude"));
        assert!(registry.skills.contains_key("config-skill"));
        assert_eq!(
            registry.skills["shared"].path.as_deref(),
            Some(project_shared.as_path())
        );
        assert_eq!(
            registry.skills["ordered-base"].path.as_deref(),
            Some(agents_ordered.as_path())
        );
        assert_eq!(
            registry.skills["ordered-sub"].path.as_deref(),
            Some(skills_ordered.as_path())
        );
    }
}
