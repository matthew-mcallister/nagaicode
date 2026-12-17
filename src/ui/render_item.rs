use std::path::Path;

use serde_json::json;

use crate::query::{DataQuery, QueryError, QueryField};
use crate::item::{Item, ItemContent, ReasoningContent};
use crate::ui::markdown::{MarkdownResult, ResumePoint};
use crate::ui::style::{Style, Theme};
use crate::ui::styled_string::StyledString;
use crate::ui::text::{SPACES, wrap_line, wrap_line_naive};
use crate::tools::ToolRegistry;

/// Dynamic renderable content.
///
/// The DataQuery impl for each RenderItem should expose a field "type" which
/// identifies the RenderItem implementation being used, in addition to its
/// inner fields.
pub trait RenderItem: std::fmt::Debug + DataQuery {
    /// Whether a vertical padding row is rendered after the item's rows.
    fn trailing_padding(&self) -> bool {
        true
    }

    /// Renders (or partially renders) the item, returning rows and a resume
    /// point for future incremental renders. Not all implementations must
    /// support incremental renders, but those that do must not be updated
    /// except for appends.
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint);
}

macro_rules! string_render_item {
    ($name:ident, $ty:literal) => {
        #[derive(Debug)]
        pub struct $name(String);

        impl $name {
            /// Creates a new item.
            pub fn new(content: impl Into<String>) -> Self {
                Self(content.into())
            }
        }

        impl DataQuery for $name {
            fn query_field<'a>(&'a self, field: &str) -> Result<QueryField<'a>, QueryError> {
                match field {
                    "" => Ok(QueryField::Value(json!({
                        "type": $ty,
                        "value": self.0,
                    }))),
                    "type" => Ok(QueryField::Value(json!($ty))),
                    "value" => Ok(QueryField::Value(self.0.clone().into())),
                    _ => Err(QueryError::InvalidField(field.to_string())),
                }
            }
        }
    };
}

string_render_item!(SystemRenderItem, "help");
string_render_item!(RewindRenderItem, "rewind_message");
string_render_item!(ErrorRenderItem, "error");
string_render_item!(UserRenderItem, "user");
string_render_item!(ThoughtRenderItem, "thought");
string_render_item!(ResponseRenderItem, "response");
string_render_item!(CommandPromptRenderItem, "command_prompt");
string_render_item!(CommandOutputRenderItem, "command_output");

impl RenderItem for SystemRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        _resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        (render_help(theme, width, &self.0), Default::default())
    }
}

impl RenderItem for RewindRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        _resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        (render_rewind_message(theme, width, &self.0), Default::default())
    }
}

impl RenderItem for ErrorRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        _resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        (render_error(theme, width, &self.0), Default::default())
    }
}

impl RenderItem for UserRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        _resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        (render_prompt(theme, width, &self.0), Default::default())
    }
}

impl RenderItem for ThoughtRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        let result = render_thought(theme, width, &self.0, resume);
        (result.rows, result.resume_point)
    }
}

impl RenderItem for ResponseRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        let result = render_markdown(theme, width, &self.0, resume);
        (result.rows, result.resume_point)
    }
}

impl RenderItem for CommandPromptRenderItem {
    fn trailing_padding(&self) -> bool {
        false
    }

    fn render(
        &self,
        theme: &Theme,
        width: usize,
        _resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        (render_command_prompt(theme, width, &self.0), Default::default())
    }
}

impl RenderItem for CommandOutputRenderItem {
    fn render(
        &self,
        theme: &Theme,
        width: usize,
        _resume: ResumePoint,
    ) -> (Vec<StyledString>, ResumePoint) {
        (render_command_output(theme, width, &self.0), Default::default())
    }
}

pub fn get_item_content(
    tools: &ToolRegistry,
    cwd: &Path,
    item: &Item,
) -> Option<Box<dyn RenderItem>> {
    Some(match &item.content {
        ItemContent::UserText(text) => Box::new(UserRenderItem::new(text.clone())),
        ItemContent::ResponseText(text) => {
            Box::new(ResponseRenderItem::new(text.clone()))
        }
        ItemContent::Reasoning(ReasoningContent { text, summary, .. }) => {
            let text = text.clone().or_else(|| summary.clone())?;
            Box::new(ThoughtRenderItem::new(text))
        }
        ItemContent::ToolCall(_) => return None,
        ItemContent::ToolOutput(content) => tools.render_to_ui(cwd, content)?,
    })
}

pub fn render_help(
    theme: &Theme,
    width: usize,
    content: &str,
) -> Vec<StyledString> {
    content.lines().flat_map(|line| {
        wrap_line(width - 4, line)
            .into_iter()
            .map(|row| {
                let style = Style::new(theme.text_subtle, theme.bg_base);
                let mut s = StyledString::new(style, width + 4);
                s.push("▐ ", 2);
                s.set_text(theme.text_quote);
                s.push(&row.to_padded_string(width - 4), width - 4);
                s.push("  ", 2);
                s
            })
        })
        .collect()
}

pub fn render_rewind_message(
    theme: &Theme,
    width: usize,
    content: &str,
) -> Vec<StyledString> {
    let style = Style::new(theme.text_subtle, theme.bg_base);
    content.lines().flat_map(|line| {
        wrap_line(width - 4, line)
            .into_iter()
            .map(|row| {
                let mut s = StyledString::new(style, width + 4);
                s.push("  ", 2);
                s.push(&row.to_padded_string(width - 4), width - 4);
                s.push("  ", 2);
                s
            })
        })
        .collect()
}

pub fn render_error(
    theme: &Theme,
    width: usize,
    content: &str,
) -> Vec<StyledString> {
    content.lines().flat_map(|line| {
        wrap_line(width - 4, line)
            .into_iter()
            .map(|row| {
                let style = Style::new(theme.text_error, theme.bg_base);
                let mut s = StyledString::new(style, width + 4);
                s.push("▐ ", 2);
                s.set_text(theme.text_subtle);
                s.push(&row.to_padded_string(width - 4), width - 4);
                s.push("  ", 2);
                s
            })
        })
        .collect()
}

pub fn render_prompt(
    theme: &Theme,
    width: usize,
    content: &str,
) -> Vec<StyledString> {
    if content.is_empty() {
        return Vec::new();
    }
    let style = Style::new(theme.text_base, theme.bg_prompt);
    let marks_style = Style::new(theme.text_scroll_bar_focused, theme.bg_prompt);
    let header_style = Style::new(theme.text_header, theme.bg_prompt);

    const FLAIR: [char; 8] = ['█', '█', '▓', '▒', '░', '░', '░', '░'];

    let wrapped: Vec<_> = content
        .lines()
        .flat_map(|line| wrap_line(width - 5, line))
        .collect();
    let max_rows = wrapped.len() + 4;
    let push_flair = |s: &mut StyledString, row: usize| {
        let i = if max_rows <= FLAIR.len() {
            row
        } else {
            (row * FLAIR.len()) / max_rows
        };
        let ch = FLAIR[i];
        let mut buf = [0; 4];
        s.push(ch.encode_utf8(&mut buf), 1);
    };

    let make_padding = |row: usize| {
        let mut s = StyledString::new(marks_style, width + 4);
        push_flair(&mut s, row);
        s.set_style(style);
        s.push(&SPACES[..width - 1], width - 1);
        s
    };

    let mut header = StyledString::new(marks_style, width + 4);
    push_flair(&mut header, 1);
    header.set_style(style);
    header.push("  ", 2);
    header.set_style(header_style);
    header.push("You", 3);
    header.set_style(style);
    header.pad_to_width(width - 2);
    header.push("  ", 2);

    let mut rows = vec![make_padding(0), header, make_padding(2)];
    let mut row_index = 3;
    for wrapped_row in &wrapped {
        let mut s = StyledString::new(marks_style, width + 4);
        push_flair(&mut s, row_index);
        row_index += 1;
        s.set_style(style);
        s.push("  ", 2);
        s.push(&wrapped_row.to_padded_string(width - 5), width - 5);
        s.push("  ", 2);
        rows.push(s);
    }
    rows.push(make_padding(row_index));
    rows
}

pub fn render_markdown(
    theme: &Theme,
    width: usize,
    content: &str,
    resume: ResumePoint,
) -> MarkdownResult {
    let content = &content[resume.offset..];
    let mut result = crate::ui::markdown::render_markdown(theme, width - 4, content);
    for row in result.rows.iter_mut() {
        let mut padded = StyledString::new(theme.base_style(), width + 4);
        padded.push("  ", 2);
        padded.push_styled(row);
        padded.pad_to_width(width);
        *row = padded;
    }
    result.resume_point = resume.add(result.resume_point);
    result
}

pub fn render_thought(
    theme: &Theme,
    width: usize,
    content: &str,
    resume: ResumePoint,
) -> MarkdownResult {
    let content = &content[resume.offset..];
    let bar_style = Style::new(theme.text_thought, theme.bg_base);
    let mut result = crate::ui::markdown::render_markdown(theme, width - 4, content);
    for row in result.rows.iter_mut() {
        let mut padded = StyledString::new(bar_style, width + 4);
        padded.push("▐ ", 2);
        padded.push_styled(row);
        padded.pad_to_width(width);
        *row = padded;
    }
    result.resume_point = resume.add(result.resume_point);
    result
}

pub fn render_command_prompt(
    theme: &Theme,
    width: usize,
    content: &str,
) -> Vec<StyledString> {
    let style = Style::new(theme.text_base, theme.bg_base);
    content
        .lines()
        .flat_map(|line| {
            wrap_line_naive(width - 4, line).into_iter().map(|row| {
                let mut s = StyledString::new(style, width + 4);
                s.push("  ", 2);
                s.push(&row.to_padded_string(width - 4), width - 4);
                s.push("  ", 2);
                s
            })
        })
        .collect()
}

pub fn render_command_output(theme: &Theme, width: usize, content: &str) -> Vec<StyledString> {
    let style = Style::new(theme.text_subtle, theme.bg_base);
    content
        .lines()
        .flat_map(|line| {
            wrap_line_naive(width - 4, line).into_iter().map(|row| {
                let mut s = StyledString::new(style, width + 4);
                s.push("  ", 2);
                s.push(&row.to_padded_string(width - 4), width - 4);
                s.push("  ", 2);
                s
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::ui::canvas::render_canvas;
    use crate::ui::style::testing::SetItalic;
    use crate::ui::style::{Style, THEME_DARK};

    #[test]
    fn test_render_help() {
        let theme = &THEME_DARK;
        let help_style = Style::new(theme.text_subtle, theme.bg_base);
        let italic = SetItalic;

        fn render(content: &str, width: usize) -> String {
            let mut lines = super::render_help(&THEME_DARK, width, content);
            render_canvas(&mut lines[..])
        }

        assert_eq!(render("hello", 14), format!("{help_style}▐ {italic}hello       "));
        assert_eq!(render("foo\nbar", 12), format!("{help_style}▐ {italic}foo       \n{help_style}▐ {italic}bar       "));
        assert_eq!(render("hello world", 12), format!("{help_style}▐ {italic}hello     \n{help_style}▐ {italic}world     "));
        assert_eq!(render("", 8), "");
    }

    #[test]
    fn test_render_rewind_message() {
        let theme = &THEME_DARK;
        let style = Style::new(theme.text_subtle, theme.bg_base);

        fn render(content: &str, width: usize) -> String {
            let mut lines = super::render_rewind_message(&THEME_DARK, width, content);
            render_canvas(&mut lines[..])
        }

        assert_eq!(render("hello", 14), format!("{style}  hello       "));
        assert_eq!(render("foo\nbar", 12), format!("{style}  foo       \n{style}  bar       "));
        assert_eq!(render("hello world", 12), format!("{style}  hello     \n{style}  world     "));
        assert_eq!(render("", 8), "");
    }

    #[test]
    fn test_render_error() {
        use crate::ui::style::UpdateStyle;

        let theme = &THEME_DARK;
        let error_style = Style::new(theme.text_error, theme.bg_base);
        let subtle_style = Style::new(theme.text_subtle, theme.bg_base);
        let transition = UpdateStyle(error_style, subtle_style);

        fn render(content: &str, width: usize) -> String {
            let mut lines = super::render_error(&THEME_DARK, width, content);
            render_canvas(&mut lines[..])
        }

        assert_eq!(render("hello", 12), format!("{error_style}▐ {transition}hello     "));
        assert_eq!(render("foo\nbar", 12), format!("{error_style}▐ {transition}foo       \n{error_style}▐ {transition}bar       "));
        assert_eq!(render("hello world", 12), format!("{error_style}▐ {transition}hello     \n{error_style}▐ {transition}world     "));
        assert_eq!(render("", 8), "");
    }

    #[test]
    fn test_render_thought() {
        use crate::ui::style::UpdateStyle;

        let theme = &THEME_DARK;
        let base_style = theme.base_style();
        let thought_style = Style::new(theme.text_thought, theme.bg_base);
        let transition = UpdateStyle(thought_style, base_style);

        fn render(content: &str, width: usize) -> String {
            let mut lines = super::render_thought(&THEME_DARK, width, content, Default::default()).rows;
            render_canvas(&mut lines[..])
        }

        assert_eq!(render("hello", 14), format!("{thought_style}▐ {transition}hello       "));
        assert_eq!(render("foo\nbar", 12), format!("{thought_style}▐ {transition}foo bar   "));
        assert_eq!(render("hello world", 12), format!("{thought_style}▐ {transition}hello     \n{thought_style}▐ {transition}world     "));
        assert_eq!(render("", 8), "");
    }

    #[test]
    fn test_render_prompt() {
        use crate::ui::style::UpdateStyle;

        let theme = &THEME_DARK;
        let prompt_style = Style::new(theme.text_base, theme.bg_prompt);
        let marks_style = Style::new(theme.text_scroll_bar_focused, theme.bg_prompt);
        let header_style = Style::new(theme.text_header, theme.bg_prompt);
        let from_marks = UpdateStyle(marks_style, prompt_style);
        let from_prompt = UpdateStyle(prompt_style, header_style);
        let to_prompt = UpdateStyle(header_style, prompt_style);

        fn render(content: &str, width: usize) -> String {
            let mut lines = super::render_prompt(&THEME_DARK, width, content);
            render_canvas(&mut lines[..])
        }

        assert_eq!(
            render("hello", 20),
            format!(
                "{marks_style}█{from_marks}                   \n\
                 {marks_style}█{from_marks}  {from_prompt}You{to_prompt}              \n\
                 {marks_style}▓{from_marks}                   \n\
                 {marks_style}▒{from_marks}  hello            \n\
                 {marks_style}░{from_marks}                   "
            )
        );
        assert_eq!(
            render("foo\nbar", 16),
            format!(
                "{marks_style}█{from_marks}               \n\
                 {marks_style}█{from_marks}  {from_prompt}You{to_prompt}          \n\
                 {marks_style}▓{from_marks}               \n\
                 {marks_style}▒{from_marks}  foo          \n\
                 {marks_style}░{from_marks}  bar          \n\
                 {marks_style}░{from_marks}               "
            )
        );
        assert_eq!(
            render("hello world foo", 16),
            format!(
                "{marks_style}█{from_marks}               \n\
                 {marks_style}█{from_marks}  {from_prompt}You{to_prompt}          \n\
                 {marks_style}▓{from_marks}               \n\
                 {marks_style}▒{from_marks}  hello world  \n\
                 {marks_style}░{from_marks}   foo         \n\
                 {marks_style}░{from_marks}               "
            )
        );
        assert_eq!(render("", 8), "");
    }

    #[test]
    fn test_render_command() {
        let theme = &THEME_DARK;
        let prompt_style = Style::new(theme.text_base, theme.bg_base);
        let output_style = Style::new(theme.text_subtle, theme.bg_base);

        fn render_prompt(content: &str, width: usize) -> String {
            let mut lines = super::render_command_prompt(&THEME_DARK, width, content);
            render_canvas(&mut lines[..])
        }
        fn render_output(content: &str, width: usize) -> String {
            let mut lines = super::render_command_output(&THEME_DARK, width, content);
            render_canvas(&mut lines[..])
        }

        assert_eq!(
            render_prompt("!foo", 14),
            format!("{prompt_style}  !foo        ")
        );
        assert_eq!(
            render_prompt("!foo\n!bar", 14),
            format!("{prompt_style}  !foo        \n{prompt_style}  !bar        ")
        );
        assert_eq!(
            render_prompt("!hello world foo", 14),
            format!("{prompt_style}  !hello wor  \n{prompt_style}  ld foo      ")
        );
        assert_eq!(
            render_output("ok", 14),
            format!("{output_style}  ok          ")
        );
        assert_eq!(
            render_output("line1\nline2", 14),
            format!("{output_style}  line1       \n{output_style}  line2       ")
        );
        assert_eq!(render_prompt("", 8), "");
        assert_eq!(render_output("", 8), "");
    }

    #[test]
    fn test_render_item_query() {
        use super::*;

        use crate::item::ToolRenderInfo;
        use crate::query::QueryError;
        use crate::tools::ToolRenderer;
        use crate::tools::sh::ShRenderer;

        let user = UserRenderItem::new("hello");
        assert_eq!(user.query("/").unwrap(), json!({"type": "user", "value": "hello"}));
        assert_eq!(user.query("/type").unwrap(), json!("user"));
        assert_eq!(user.query("/value").unwrap(), json!("hello"));
        assert!(matches!(user.query("/missing"), Err(QueryError::InvalidField(_))));
        assert!(user.trailing_padding());

        let command = CommandPromptRenderItem::new("!foo");
        assert_eq!(command.query("/").unwrap(), json!({"type": "command_prompt", "value": "!foo"}));
        assert!(!command.trailing_padding());

        let input = json!({"command": "echo hi"});
        let output = json!({"stdout": "hi\n", "stderr": "", "return_code": 0});
        let info = ToolRenderInfo {
            tool_name: "sh",
            cwd: Path::new(""),
            args: &input,
            output: &output,
        };
        let item = ShRenderer.render_to_ui(&info).unwrap();
        assert_eq!(
            item.query("/").unwrap(),
            json!({"type": "sh", "cmd_line": "echo hi", "stdout": "hi\n", "stderr": ""})
        );
        assert_eq!(item.query("/type").unwrap(), json!("sh"));
        assert_eq!(item.query("/stdout").unwrap(), json!("hi\n"));
        assert_eq!(item.query("/stderr").unwrap(), json!(""));
    }
}
