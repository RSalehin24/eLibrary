//! The table of contents: the EPUB 3 navigation document, or the EPUB 2 NCX.

use crate::epub_path::{dir_of, resolve};
use crate::epub_xml::{Item, Tag};

/// One entry of the table of contents; `depth` 0 is the top level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub path: String,
    pub fragment: Option<String>,
    pub depth: u8,
}

/// A link being read: its target and the text collected so far.
struct Link {
    path: String,
    fragment: Option<String>,
    title: String,
}

#[derive(Default)]
struct State {
    depth: u8,
    in_toc: bool,
    link: Option<Link>,
    out: Vec<TocEntry>,
}

fn push_entry(state: &mut State, link: Link) {
    if !link.title.is_empty() {
        state.out.push(TocEntry {
            title: link.title,
            path: link.path,
            fragment: link.fragment,
            depth: state.depth.saturating_sub(1),
        });
    }
}

fn is_toc(tag: &Tag) -> bool {
    tag.attr("type")
        .is_some_and(|kinds| kinds.split_whitespace().any(|kind| kind == "toc"))
}

fn begin_link(state: &mut State, base: &str, tag: &Tag) {
    // why: a link with no usable target (for example an external one) is skipped, not fatal.
    state.link = tag
        .attr("href")
        .and_then(|href| resolve(base, href).ok())
        .map(|(path, fragment)| Link {
            path,
            fragment,
            title: String::new(),
        });
}

fn nav_open(state: &mut State, base: &str, tag: &Tag) {
    match tag.name.as_str() {
        "nav" => state.in_toc = state.in_toc || is_toc(tag),
        "ol" if state.in_toc => state.depth += 1,
        "a" if state.in_toc => begin_link(state, base, tag),
        _ => (),
    }
}

fn nav_close(state: &mut State, name: &str) {
    match name {
        "nav" => state.in_toc = false,
        "ol" if state.in_toc => state.depth = state.depth.saturating_sub(1),
        "a" if state.in_toc => state
            .link
            .take()
            .into_iter()
            .for_each(|l| push_entry(state, l)),
        _ => (),
    }
}

fn add_text(link: &mut Option<Link>, text: &str) {
    let Some(link) = link else { return };
    if !link.title.is_empty() {
        link.title.push(' ');
    }
    link.title.push_str(text);
}

/// The entries of an EPUB 3 navigation document found at `nav_path`.
///
#[must_use]
pub(crate) fn nav(items: &[Item], nav_path: &str) -> Vec<TocEntry> {
    let base = dir_of(nav_path);
    let mut state = State::default();
    for item in items {
        match item {
            Item::Open(tag) => nav_open(&mut state, base, tag),
            Item::Close(name) => nav_close(&mut state, name),
            Item::Text(text) if state.in_toc => add_text(&mut state.link, text),
            Item::Empty(_) | Item::Text(_) => (),
        }
    }
    state.out
}

#[derive(Default)]
struct Ncx {
    depth: u8,
    in_label: bool,
    title: String,
    out: Vec<TocEntry>,
}

fn ncx_content(state: &mut Ncx, base: &str, tag: &Tag) {
    let target = tag.attr("src").and_then(|src| resolve(base, src).ok());
    let Some((path, fragment)) = target else {
        return;
    };
    if !state.title.is_empty() {
        state.out.push(TocEntry {
            title: std::mem::take(&mut state.title),
            path,
            fragment,
            depth: state.depth.saturating_sub(1),
        });
    }
}

fn ncx_open(state: &mut Ncx, base: &str, tag: &Tag) {
    match tag.name.as_str() {
        "navPoint" => {
            state.depth += 1;
            state.title.clear();
        }
        "navLabel" => state.in_label = true,
        "content" => ncx_content(state, base, tag),
        _ => (),
    }
}

fn ncx_close(state: &mut Ncx, name: &str) {
    match name {
        "navPoint" => state.depth = state.depth.saturating_sub(1),
        "navLabel" => state.in_label = false,
        _ => (),
    }
}

/// The entries of an EPUB 2 NCX found at `ncx_path`.
#[must_use]
pub(crate) fn ncx(items: &[Item], ncx_path: &str) -> Vec<TocEntry> {
    let base = dir_of(ncx_path);
    let mut state = Ncx::default();
    for item in items {
        match item {
            Item::Open(tag) | Item::Empty(tag) => ncx_open(&mut state, base, tag),
            Item::Close(name) => ncx_close(&mut state, name),
            Item::Text(text) if state.in_label => state.title.push_str(text),
            Item::Text(_) => (),
        }
    }
    state.out
}
