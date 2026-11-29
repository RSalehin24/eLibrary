//! Assembles the files of a whole EPUB from a curated document (builder README, "Page order"):
//! cover, title, book information, dedication, front sections, contents, chapters, end sections,
//! with navigation, package document, stylesheet, cover image and fonts. Pure and deterministic:
//! the same input gives the same files in the same order.

use std::collections::BTreeMap;

use contracts_ids::{BookId, SectionId, VersionId};
use domain_document::{Block, BlockId, FrontKind, Node, SectionTree, TocPolicy};
use domain_structure::{FrontLabels, Navigation};
use domain_text::DisplayText;

use crate::nav::{NavMeta, nav_xhtml, ncx, page_href};
use crate::opf::{Contributor, ManifestItem, OpfMeta, Series, container_xml, identifier, opf};
use crate::package::PackageFile;
use crate::pages::{PageStyle, book_info_page, chapter_page, contents_page, title_page};
use crate::xml::escape;

/// The book's metadata as the package document and title page show it.
#[derive(Debug, Clone)]
pub struct BookMeta {
    pub title: DisplayText,
    pub language: String,
    pub contributors: Vec<Contributor>,
    pub publisher: Option<DisplayText>,
    pub date: Option<String>,
    pub series: Option<Series>,
    /// `YYYY-MM-DDThh:mm:ssZ`, fixed from the document.
    pub modified: String,
}

/// Page headings in the book's language (INV-ING-021).
#[derive(Debug, Clone)]
pub struct Labels {
    pub contents: DisplayText,
    pub dedication: DisplayText,
    pub book_info: DisplayText,
    /// Title of front pages that have no heading of their own.
    pub others: DisplayText,
}

#[derive(Debug, Clone)]
pub struct Cover {
    pub bytes: Vec<u8>,
    /// `image/jpeg`, `image/png` or `image/webp`.
    pub media_type: String,
}

#[derive(Debug, Clone)]
pub struct Font {
    /// File name under `fonts/`.
    pub file_name: String,
    pub bytes: Vec<u8>,
}

/// Everything the package is made from.
#[derive(Debug, Clone)]
pub struct BuildInput<'a> {
    pub book: BookId,
    pub version: VersionId,
    pub meta: &'a BookMeta,
    pub labels: &'a Labels,
    pub tree: &'a SectionTree,
    pub blocks: &'a [Block],
    /// Key-value lines of the book information page, in order.
    pub book_info: &'a [(DisplayText, DisplayText)],
    pub cover: Option<&'a Cover>,
    pub fonts: &'a [Font],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// The tree places a block that is not among the blocks given.
    MissingBlock(BlockId),
    /// The package document was refused.
    Opf(crate::opf::OpfError),
    /// The cover media type is not one the package accepts.
    BadCoverType(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingBlock(id) => write!(f, "block {id} is placed but was not given"),
            Self::Opf(error) => write!(f, "package document: {error}"),
            Self::BadCoverType(kind) => write!(f, "unsupported cover type {kind:?}"),
        }
    }
}

impl std::error::Error for BuildError {}

const OEBPS: &str = "OEBPS/";
const XHTML: &str = "application/xhtml+xml";

fn style() -> &'static str {
    "body{font-family:\"Noto Serif Bengali\",serif;line-height:1.6;margin:1em}h1,h2,h3,h4,h5,h6{line-height:1.3}hr{border:0;border-top:1px solid #888;margin:1.5em 0}p.li{margin:0.2em 0}img.cover{max-width:100%;height:auto}\n"
}

fn font_face(font: &Font) -> String {
    let weight = if font.file_name.to_lowercase().contains("bold") {
        700
    } else {
        400
    };
    format!(
        "@font-face{{font-family:\"Noto Serif Bengali\";font-weight:{weight};src:url(\"fonts/{}\")}}\n",
        font.file_name
    )
}

fn stylesheet(fonts: &[Font]) -> String {
    let faces: String = fonts.iter().map(font_face).collect();
    [faces, style().to_owned()].concat()
}

fn extension(media_type: &str) -> Option<&'static str> {
    match media_type {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn cover_page(style: &PageStyle, title: &DisplayText, image: &str) -> String {
    let lang = escape(&style.language);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"{lang}\" xml:lang=\"{lang}\"><head><meta charset=\"utf-8\"/><title>{0}</title><link rel=\"stylesheet\" type=\"text/css\" href=\"{1}\"/></head><body><section epub:type=\"cover\"><img class=\"cover\" src=\"{2}\" alt=\"{0}\"/></section></body></html>\n",
        escape(title.as_str()),
        escape(&style.stylesheet),
        escape(image)
    )
}

/// A page in the spine: its manifest id, its path under `OEBPS/` and its XHTML.
struct Page {
    id: String,
    href: String,
    xhtml: String,
}

fn page(id: &str, href: &str, xhtml: String) -> Page {
    Page {
        id: id.to_owned(),
        href: href.to_owned(),
        xhtml,
    }
}

/// The blocks of `ids` from the lookup, or the first id that is missing.
fn gather<'a>(
    lookup: &BTreeMap<BlockId, &'a Block>,
    ids: &[BlockId],
) -> Result<Vec<&'a Block>, BuildError> {
    ids.iter()
        .map(|id| lookup.get(id).copied().ok_or(BuildError::MissingBlock(*id)))
        .collect()
}

/// Body and back-matter nodes that are pages, in reading order.
fn node_pages(tree: &SectionTree) -> Vec<&Node> {
    tree.nodes()
        .into_iter()
        .map(|(_, node)| node)
        .filter(|n| !n.own_blocks.is_empty())
        .collect()
}

fn section_page(
    style: &PageStyle,
    lookup: &BTreeMap<BlockId, &Block>,
    (id, title, ids): (SectionId, &DisplayText, &[BlockId]),
) -> Result<Page, BuildError> {
    let blocks = gather(lookup, ids)?;
    let xhtml = chapter_page(style, (id, title), &blocks);
    Ok(page(&format!("s-{id}"), &page_href(id), xhtml))
}

fn front_pages(
    input: &BuildInput<'_>,
    style: &PageStyle,
    lookup: &BTreeMap<BlockId, &Block>,
) -> Result<Vec<Page>, BuildError> {
    let labels = input.labels;
    input
        .tree
        .front
        .iter()
        .filter(|slot| !slot.blocks.is_empty())
        .map(|slot| {
            let title = match slot.kind {
                FrontKind::Dedication => labels.dedication.clone(),
                FrontKind::BookInfo => labels.book_info.clone(),
                FrontKind::Named => slot.title.clone().unwrap_or_else(|| labels.others.clone()),
                FrontKind::Unnamed => labels.others.clone(),
            };
            section_page(style, lookup, (slot.id, &title, &slot.blocks))
        })
        .collect()
}

fn opf_meta(input: &BuildInput<'_>) -> OpfMeta {
    let meta = input.meta;
    OpfMeta {
        identifier: identifier(input.book, input.version),
        title: meta.title.clone(),
        language: meta.language.clone(),
        contributors: meta.contributors.clone(),
        publisher: meta.publisher.clone(),
        date: meta.date.clone(),
        series: meta.series.clone(),
        modified: meta.modified.clone(),
    }
}

fn manifest_item(page: &Page) -> ManifestItem {
    ManifestItem {
        id: page.id.clone(),
        href: page.href.clone(),
        media_type: XHTML.to_owned(),
        properties: None,
    }
}

fn file(path: &str, bytes: impl Into<Vec<u8>>) -> PackageFile {
    PackageFile {
        path: path.to_owned(),
        bytes: bytes.into(),
    }
}

/// The pages before the front sections: cover, title, book information.
fn leading_pages(input: &BuildInput<'_>, style: &PageStyle, cover_ext: Option<&str>) -> Vec<Page> {
    let cover = cover_ext.map(|ext| {
        let image = format!("../images/cover.{ext}");
        page(
            "cover-page",
            "text/cover.xhtml",
            cover_page(style, &input.meta.title, &image),
        )
    });
    let title = page(
        "title",
        "text/title.xhtml",
        title_page(style, &input.meta.title, None),
    );
    let info = (!input.book_info.is_empty()).then(|| {
        let xhtml = book_info_page(style, &input.labels.book_info, input.book_info);
        page("info", "text/info.xhtml", xhtml)
    });
    cover.into_iter().chain(Some(title)).chain(info).collect()
}

/// Front sections, the contents page, then body and back matter.
fn body_pages(
    input: &BuildInput<'_>,
    style: &PageStyle,
    (lookup, navigation): (&BTreeMap<BlockId, &Block>, &Navigation),
) -> Result<Vec<Page>, BuildError> {
    let mut pages = front_pages(input, style, lookup)?;
    if input.tree.toc == TocPolicy::FromTree {
        let xhtml = contents_page(style, &input.labels.contents, &navigation.contents_page());
        pages.push(page("contents", "text/contents.xhtml", xhtml));
    }
    for node in node_pages(input.tree) {
        pages.push(section_page(
            style,
            lookup,
            (node.id, &node.title, &node.own_blocks),
        )?);
    }
    Ok(pages)
}

/// What the package is made of besides the navigation.
struct Assembled {
    pages: Vec<Page>,
    cover_ext: Option<&'static str>,
}

/// Builds the files of the package, in a fixed order, ready for [`crate::write_package`].
///
/// # Errors
/// [`BuildError`] for a placed block that was not given, a refused package document or an
/// unsupported cover type.
pub fn assemble(input: &BuildInput<'_>) -> Result<Vec<PackageFile>, BuildError> {
    let style = PageStyle {
        language: input.meta.language.clone(),
        stylesheet: "../style.css".to_owned(),
    };
    let lookup: BTreeMap<BlockId, &Block> = input.blocks.iter().map(|b| (b.id, b)).collect();
    let labels = FrontLabels {
        dedication: input.labels.dedication.clone(),
        book_info: input.labels.book_info.clone(),
    };
    let navigation = Navigation::from_tree(input.tree, &labels);
    let cover_ext = input
        .cover
        .map(|c| {
            extension(&c.media_type).ok_or_else(|| BuildError::BadCoverType(c.media_type.clone()))
        })
        .transpose()?;
    let mut pages = leading_pages(input, &style, cover_ext);
    pages.extend(body_pages(input, &style, (&lookup, &navigation))?);
    package_files(input, &navigation, &Assembled { pages, cover_ext })
}

fn item(
    id: &str,
    (href, media_type): (&str, &str),
    properties: Option<&'static str>,
) -> ManifestItem {
    ManifestItem {
        id: id.to_owned(),
        href: href.to_owned(),
        media_type: media_type.to_owned(),
        properties,
    }
}

fn manifest(input: &BuildInput<'_>, assembled: &Assembled) -> Vec<ManifestItem> {
    let fixed = [
        item("nav", ("nav.xhtml", XHTML), Some("nav")),
        item("ncx", ("toc.ncx", "application/x-dtbncx+xml"), None),
        item("css", ("style.css", "text/css"), None),
    ];
    let cover = input.cover.zip(assembled.cover_ext).map(|(c, ext)| {
        item(
            "cover-image",
            (&format!("images/cover.{ext}"), &c.media_type),
            Some("cover-image"),
        )
    });
    let fonts = input.fonts.iter().enumerate().map(|(n, font)| {
        item(
            &format!("font{n}"),
            (&format!("fonts/{}", font.file_name), "font/ttf"),
            None,
        )
    });
    fixed
        .into_iter()
        .chain(assembled.pages.iter().map(manifest_item))
        .chain(cover)
        .chain(fonts)
        .collect()
}

fn nav_meta(input: &BuildInput<'_>) -> NavMeta {
    NavMeta {
        identifier: identifier(input.book, input.version),
        title: input.meta.title.clone(),
        language: input.meta.language.clone(),
        contents_label: input.labels.contents.clone(),
    }
}

/// The assets after the pages: cover image and fonts.
fn asset_files(input: &BuildInput<'_>, cover_ext: Option<&str>) -> Vec<PackageFile> {
    let cover = input
        .cover
        .zip(cover_ext)
        .map(|(c, ext)| file(&format!("{OEBPS}images/cover.{ext}"), c.bytes.clone()));
    let fonts = input
        .fonts
        .iter()
        .map(|f| file(&format!("{OEBPS}fonts/{}", f.file_name), f.bytes.clone()));
    cover.into_iter().chain(fonts).collect()
}

fn package_files(
    input: &BuildInput<'_>,
    navigation: &Navigation,
    assembled: &Assembled,
) -> Result<Vec<PackageFile>, BuildError> {
    let nav_meta = nav_meta(input);
    let spine: Vec<String> = assembled.pages.iter().map(|p| p.id.clone()).collect();
    let items = manifest(input, assembled);
    let package = opf(&opf_meta(input), &items, &spine).map_err(BuildError::Opf)?;
    let head = [
        file(
            "META-INF/container.xml",
            container_xml(&format!("{OEBPS}content.opf")),
        ),
        file(&format!("{OEBPS}content.opf"), package),
        file(
            &format!("{OEBPS}nav.xhtml"),
            nav_xhtml(navigation, &nav_meta),
        ),
        file(&format!("{OEBPS}toc.ncx"), ncx(navigation, &nav_meta)),
        file(&format!("{OEBPS}style.css"), stylesheet(input.fonts)),
    ];
    let pages = assembled
        .pages
        .iter()
        .map(|p| file(&format!("{OEBPS}{}", p.href), p.xhtml.as_bytes()));
    let assets = asset_files(input, assembled.cover_ext);
    Ok(head.into_iter().chain(pages).chain(assets).collect())
}
