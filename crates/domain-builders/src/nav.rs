//! The EPUB 3 navigation document and the NCX, both rendered from one [`Navigation`].

use contracts_ids::SectionId;
use domain_structure::{NavItem, Navigation};
use domain_text::DisplayText;

use crate::xml::escape;

/// What the documents need besides the navigation.
#[derive(Debug, Clone)]
pub struct NavMeta {
    /// `dc:identifier`, for example `urn:uuid:...`.
    pub identifier: String,
    pub title: DisplayText,
    /// BCP 47 tag of the book's language.
    pub language: String,
    /// Heading of the contents list in the book's language.
    pub contents_label: DisplayText,
}

/// The file a page is written to, relative to the package's content directory. Derived from the
/// section id alone, so it is stable across rebuilds.
#[must_use]
pub fn page_href(page: SectionId) -> String {
    format!("text/{}", page_file(page))
}

/// The page's file name inside `text/`, for links from one page to another.
#[must_use]
pub fn page_file(page: SectionId) -> String {
    format!("{page}.xhtml")
}

/// The depth each entry is written at: never less than 1 and never more than one below the
/// entry before it, so the nesting is always well formed.
pub(crate) fn clamped(items: &[NavItem]) -> Vec<usize> {
    let mut previous = 0_usize;
    items
        .iter()
        .map(|item| {
            let depth = item.depth.min(previous + 1).max(1);
            previous = depth;
            depth
        })
        .collect()
}

/// Each entry with its depth and the depth of the entry after it (1 after the last).
fn with_next<'a>(
    items: &'a [NavItem],
    depths: &'a [usize],
) -> impl Iterator<Item = (&'a NavItem, usize, usize)> {
    let next = depths.iter().skip(1).copied().chain(std::iter::once(1));
    items
        .iter()
        .zip(depths.iter().copied())
        .zip(next)
        .map(|((item, here), next)| (item, here, next))
}

fn li_open(item: &NavItem) -> String {
    [
        "<li><a href=\"",
        &escape(&page_href(item.target)),
        "\">",
        &escape(item.title.as_str()),
        "</a>",
    ]
    .concat()
}

/// What closes an entry when the next one is at `next`: a child list opens when it is deeper,
/// otherwise the entry and as many parents as the depth drops.
fn li_close(here: usize, next: usize) -> String {
    if next > here {
        return "<ol>".to_owned();
    }
    ["</li>".to_owned(), "</ol></li>".repeat(here - next)].concat()
}

fn list_html(items: &[NavItem]) -> String {
    let depths = clamped(items);
    let body: String = with_next(items, &depths)
        .map(|(item, here, next)| [li_open(item), li_close(here, next)].concat())
        .collect();
    ["<ol>", &body, "</ol>"].concat()
}

/// The EPUB 3 navigation document: the contents list and landmarks. Lists every entry of the
/// navigation, front and back matter included.
#[must_use]
pub fn nav_xhtml(navigation: &Navigation, meta: &NavMeta) -> String {
    let lang = escape(&meta.language);
    let first = navigation
        .pages()
        .first()
        .map(|page| escape(&page_href(*page)));
    let landmarks = first.map_or_else(String::new, |href| {
        format!(
            "<nav epub:type=\"landmarks\" hidden=\"hidden\"><ol><li><a epub:type=\"bodymatter\" href=\"{href}\">{}</a></li></ol></nav>",
            escape(meta.title.as_str())
        )
    });
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{lang}\" xml:lang=\"{lang}\"><head><meta charset=\"utf-8\"/><title>{}</title></head><body><nav epub:type=\"toc\" id=\"toc\"><h1>{}</h1>{}</nav>{landmarks}</body></html>\n",
        escape(meta.title.as_str()),
        escape(meta.contents_label.as_str()),
        list_html(navigation.nav())
    )
}

fn point_open(item: &NavItem) -> String {
    let order = item.play_order.to_string();
    [
        "<navPoint id=\"np-",
        &order,
        "\" playOrder=\"",
        &order,
        "\"><navLabel><text>",
        &escape(item.title.as_str()),
        "</text></navLabel><content src=\"",
        &escape(&page_href(item.target)),
        "\"/>",
    ]
    .concat()
}

fn point_close(here: usize, next: usize) -> String {
    "</navPoint>".repeat(if next > here { 0 } else { here - next + 1 })
}

/// The NCX for readers without EPUB 3 navigation: the same entries, nested the same way, with
/// the play order of the navigation.
#[must_use]
pub fn ncx(navigation: &Navigation, meta: &NavMeta) -> String {
    let items = navigation.nav();
    let depths = clamped(items);
    let points: String = with_next(items, &depths)
        .map(|(item, here, next)| [point_open(item), point_close(here, next)].concat())
        .collect();
    let depth = navigation.nav().iter().map(|i| i.depth).max().unwrap_or(1);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\" xml:lang=\"{}\"><head><meta name=\"dtb:uid\" content=\"{}\"/><meta name=\"dtb:depth\" content=\"{depth}\"/><meta name=\"dtb:totalPageCount\" content=\"0\"/><meta name=\"dtb:maxPageNumber\" content=\"0\"/></head><docTitle><text>{}</text></docTitle><navMap>{points}</navMap></ncx>\n",
        escape(&meta.language),
        escape(&meta.identifier),
        escape(meta.title.as_str())
    )
}
