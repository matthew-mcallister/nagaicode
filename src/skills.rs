use std::fs;
use std::path::Path;

use anyhow::anyhow;
use serde::Deserialize;

use crate::error::AnyResult;

const DELIMITER: &str = "---";

const NAME_MAX_LEN: usize = 64;
const DESCRIPTION_MAX_LEN: usize = 1024;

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
}

#[derive(Deserialize)]
struct Frontmatter {
    name: String,
    description: String,
}

impl Skill {
    pub(crate) fn load(path: &Path) -> AnyResult<Self> {
        let text = fs::read_to_string(path)?;
        Self::parse(&text)
            .map_err(|e| anyhow!("failed to load skill '{}': {e}", path.display()))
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{DESCRIPTION_MAX_LEN, Skill};
    use crate::cwd::{Cwd, cwd};

    fn skill_file(text: &str) -> (Cwd, PathBuf) {
        let dir = cwd();
        let path = dir.path().join("SKILL.md");
        fs::write(&path, text).unwrap();
        (dir, path)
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
}
