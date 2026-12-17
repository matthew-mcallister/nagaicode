//! HTML-to-markdown conversion used by the web_fetch tool.

use html_to_markdown_rs::{ConversionOptions, PreprocessingOptions};
use markdown::mdast::Node;

use crate::error::AnyResult;

const MIN_PARAGRAPH_CHARS: usize = 50;
const MIN_PROSE_GAIN: usize = 200;

pub(crate) fn html_to_markdown(html: &str) -> AnyResult<String> {
    let mut settings = PreprocessingOptions::default();
    let mut markdown = render_markdown(html, settings.clone())?;

    // html_markdown_rs is pretty good, there's no universal set of
    // preprocessing options that works best for every document, so we use hill
    // climbing to look for the optimal settings according to a heuristic eval.
    let mutations: [fn(&mut PreprocessingOptions); 2] = [
        |s| s.remove_forms = false,
        |s| s.remove_navigation = false,
    ];
    for mutation in mutations {
        (settings, markdown) = climb(html, mutation, settings, markdown)?;
    }

    Ok(markdown)
}

fn climb(
    html: &str,
    mutation: fn(&mut PreprocessingOptions),
    settings: PreprocessingOptions,
    markdown: String,
) -> AnyResult<(PreprocessingOptions, String)> {
    let mut candidate_settings = settings.clone();
    mutation(&mut candidate_settings);
    let candidate_markdown = render_markdown(html, candidate_settings.clone())?;
    if improved(&markdown, &candidate_markdown) {
        Ok((candidate_settings, candidate_markdown))
    } else {
        Ok((settings, markdown))
    }
}

fn render_markdown(html: &str, settings: PreprocessingOptions) -> AnyResult<String> {
    let options = ConversionOptions {
        preprocessing: settings,
        ..Default::default()
    };
    Ok(html_to_markdown_rs::convert(html, options)?.content.unwrap_or_default())
}

/// Returns `true` if orig < candidate according to the scoring metric
fn improved(orig: &str, candidate: &str) -> bool {
    // Check if prose len increased substantially
    let prose1 = prose_len(orig);
    let prose2 = prose_len(candidate);
    prose2 > (prose1 + prose1 / 2).max(MIN_PROSE_GAIN)
}

/// Calculates the amount of "prose" in a markdown document.
///
/// Prose corresponds to plain text paragraph content. Paragraphs nested under
/// a list or table are counted, while very short paragraphs are not (these are
/// often produced by navigation, forms, and the like).
fn prose_len(markdown_text: &str) -> usize {
    let options = markdown::ParseOptions {
        constructs: markdown::Constructs {
            gfm_footnote_definition: true,
            gfm_label_start_footnote: true,
            gfm_table: true,
            math_flow: true,
            math_text: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let Ok(node) = markdown::to_mdast(markdown_text, &options) else {
        return 0;
    };
    collect_prose(&node)
}

fn collect_prose(node: &Node) -> usize {
    match node {
        Node::Paragraph(paragraph) => paragraph_prose_len(&paragraph.children),
        Node::TableCell(cell) => paragraph_prose_len(&cell.children),
        _ => node
            .children()
            .map(|children| children.iter().map(collect_prose).sum())
            .unwrap_or(0),
    }
}

fn paragraph_prose_len(children: &[Node]) -> usize {
    let len: usize = children.iter().map(inline_len).sum();
    if len >= MIN_PARAGRAPH_CHARS {
        len
    } else {
        0
    }
}

fn inline_len(node: &Node) -> usize {
    match node {
        Node::Text(text) => text.value.chars().count(),
        Node::InlineCode(code) => code.value.chars().count(),
        Node::InlineMath(math) => math.value.chars().count(),
        Node::Image(_) | Node::ImageReference(_) => 0,
        _ => node
            .children()
            .map(|children| children.iter().map(inline_len).sum())
            .unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOREM_IPSUM: &str = "\
        Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod \
        tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, \
        quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo \
        consequat.\
    ";

    #[test]
    fn test_body_in_form() {
        let html = format!("\
            <html><body>
            <nav><a href=\"/nav\">Navigation link</a><p>Short nav</p></nav>
            <form><p>{LOREM_IPSUM}</p></form>
            </body></html>\
        ");
        let markdown = html_to_markdown(&html).unwrap();
        assert!(markdown.contains(LOREM_IPSUM));
        assert!(!markdown.contains("Navigation link"));
        assert!(!markdown.contains("Short nav"));
    }

    #[test]
    fn test_body_in_nav() {
        let html = format!("\
            <html><body>
            <form><p>Form content</p></form>
            <nav><p>{LOREM_IPSUM}</p></nav>
            </body></html>\
        ");
        let markdown = html_to_markdown(&html).unwrap();
        assert!(markdown.contains(LOREM_IPSUM));
        assert!(!markdown.contains("Form content"));
    }
}
