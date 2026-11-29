//! The XHTML pages of the package (builder README, "Page order" and "Rules for the writer"):
//! title, book information, dedication, contents and chapters. Titles and metadata are escaped;
//! block markup is the sanitized inline markup of the block, written as XHTML (void elements
//! closed, named entities XML does not define replaced), never concatenated from raw text.

use contracts_ids::SectionId;
use domain_document::{Block, BlockKind};
use domain_structure::{NavItem, Part};
use domain_text::{DisplayText, ExactKey};

use crate::nav::page_file;
use crate::xml::escape;

/// Language and stylesheet every page shares.
#[derive(Debug, Clone)]
pub struct PageStyle {
    /// BCP 47 tag.
    pub language: String,
    /// Path of the stylesheet relative to the page.
    pub stylesheet: String,
}

fn document(style: &PageStyle, title: &str, body: &str) -> String {
    let lang = escape(&style.language);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{lang}\" xml:lang=\"{lang}\"><head><meta charset=\"utf-8\"/><title>{}</title><link rel=\"stylesheet\" type=\"text/css\" href=\"{}\"/></head><body>{body}</body></html>\n",
        escape(title),
        escape(&style.stylesheet)
    )
}

/// The title page: title, then the author line when there is one.
#[must_use]
pub fn title_page(style: &PageStyle, title: &DisplayText, authors: Option<&DisplayText>) -> String {
    let byline = authors.map_or_else(String::new, |a| {
        format!("<p class=\"author\">{}</p>", escape(a.as_str()))
    });
    let body = format!(
        "<section epub:type=\"titlepage\"><h1 class=\"title\">{}</h1>{byline}</section>",
        escape(title.as_str())
    );
    document(style, title.as_str(), &body)
}

fn info_row((key, value): &(DisplayText, DisplayText)) -> String {
    [
        "<p class=\"info\"><span class=\"key\">",
        &escape(key.as_str()),
        "</span> <span class=\"value\">",
        &escape(value.as_str()),
        "</span></p>",
    ]
    .concat()
}

/// The book information page: key-value lines only, in the order given.
#[must_use]
pub fn book_info_page(
    style: &PageStyle,
    heading: &DisplayText,
    lines: &[(DisplayText, DisplayText)],
) -> String {
    let rows: String = lines.iter().map(info_row).collect();
    let body = format!(
        "<section epub:type=\"frontmatter\"><h1>{}</h1>{rows}</section>",
        escape(heading.as_str())
    );
    document(style, heading.as_str(), &body)
}

fn contents_row(item: &NavItem) -> String {
    [
        "<li class=\"depth-",
        &item.depth.to_string(),
        "\"><a href=\"",
        &escape(&page_file(item.target)),
        "\">",
        &escape(item.title.as_str()),
        "</a></li>",
    ]
    .concat()
}

/// The in-book contents page: the body entries of the navigation, flat with a depth class (the
/// nav document carries the nesting).
#[must_use]
pub fn contents_page(style: &PageStyle, heading: &DisplayText, entries: &[&NavItem]) -> String {
    let rows: String = entries
        .iter()
        .filter(|item| item.part == Part::Body)
        .map(|item| contents_row(item))
        .collect();
    let body = format!(
        "<nav epub:type=\"toc\" role=\"doc-toc\"><h1>{}</h1><ol class=\"contents\">{rows}</ol></nav>",
        escape(heading.as_str())
    );
    document(style, heading.as_str(), &body)
}

/// Inline markup as XHTML: `<br>` closed and named entities XML does not define replaced.
fn xhtml_inline(html: &str) -> String {
    html.replace("<br>", "<br/>").replace("&nbsp;", "&#160;")
}

fn heading_tag(block: &Block) -> &'static str {
    match block.kind {
        BlockKind::Heading { level } => ["h2", "h3", "h4", "h5", "h6", "h6"]
            .get(usize::from(level.get().saturating_sub(1)))
            .copied()
            .unwrap_or("h6"),
        BlockKind::Paragraph
        | BlockKind::ListItem { .. }
        | BlockKind::Quote
        | BlockKind::Image
        | BlockKind::Separator
        | BlockKind::TableRow
        | BlockKind::Verse => "p",
    }
}

fn block_xhtml(block: &Block) -> String {
    let inner = xhtml_inline(block.html.as_str());
    match block.kind {
        BlockKind::Heading { .. } => {
            let tag = heading_tag(block);
            format!("<{tag}>{inner}</{tag}>")
        }
        BlockKind::Paragraph => format!("<p>{inner}</p>"),
        BlockKind::ListItem { depth } => format!("<p class=\"li depth-{depth}\">{inner}</p>"),
        BlockKind::Quote => format!("<blockquote><p>{inner}</p></blockquote>"),
        BlockKind::Separator => "<hr/>".to_owned(),
        BlockKind::TableRow => format!("<p class=\"row\">{inner}</p>"),
        BlockKind::Verse => format!("<p class=\"verse\">{inner}</p>"),
        // The image source is not carried by a block yet (I-39); the alternative text stands in.
        BlockKind::Image => format!("<p class=\"image\">{}</p>", escape(block.text.as_str())),
    }
}

/// Whether the first block already shows the section's title as a heading.
fn opens_with_title(title: &DisplayText, blocks: &[&Block]) -> bool {
    blocks.first().is_some_and(|b| {
        matches!(b.kind, BlockKind::Heading { .. })
            && ExactKey::new(b.text.as_str()) == ExactKey::new(title.as_str())
    })
}

/// One chapter or section page, carrying the stable `data-section-id`. The section's title is
/// the page heading (`h1`); when the first block already is that heading, it is that `h1`.
#[must_use]
pub fn chapter_page(
    style: &PageStyle,
    (section, title): (SectionId, &DisplayText),
    blocks: &[&Block],
) -> String {
    let (heading, rest) = match blocks.split_first() {
        Some((first, rest)) if opens_with_title(title, blocks) => (
            format!("<h1>{}</h1>", xhtml_inline(first.html.as_str())),
            rest,
        ),
        _ => (format!("<h1>{}</h1>", escape(title.as_str())), blocks),
    };
    let content: String = rest.iter().map(|b| block_xhtml(b)).collect();
    let body = format!(
        "<section epub:type=\"chapter\" data-section-id=\"{section}\">{heading}{content}</section>"
    );
    document(style, title.as_str(), &body)
}
