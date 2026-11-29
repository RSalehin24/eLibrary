//! The package document: title, language, manifest and spine (EPUB 2 and 3).

use crate::epub_error::{EpubError, ensure};
use crate::epub_path::{dir_of, resolve};
use crate::epub_xml::{Item, Tag};

/// One manifest entry with its path resolved against the package file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestItem {
    pub id: String,
    pub path: String,
    pub media_type: String,
    /// The EPUB 3 navigation document.
    pub nav: bool,
}

/// What the package document says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub title: String,
    pub language: String,
    pub manifest: Vec<ManifestItem>,
    /// Manifest ids in reading order.
    pub spine: Vec<String>,
    /// The id of the NCX the spine names (EPUB 2), if any.
    pub ncx_id: Option<String>,
}

/// The tags with this local name, whether written open or empty.
pub(crate) fn tags<'a>(items: &'a [Item], name: &'a str) -> impl Iterator<Item = &'a Tag> {
    items.iter().filter_map(move |item| match item {
        Item::Open(tag) | Item::Empty(tag) if tag.name == name => Some(tag),
        Item::Open(_) | Item::Empty(_) | Item::Close(_) | Item::Text(_) => None,
    })
}

/// The text right after the first opening tag of this name.
fn first_text(items: &[Item], name: &str) -> String {
    let at = items
        .iter()
        .position(|item| matches!(item, Item::Open(tag) if tag.name == name));
    match at.and_then(|index| items.get(index + 1)) {
        Some(Item::Text(text)) => text.clone(),
        _ => String::new(),
    }
}

/// The rootfile path of `META-INF/container.xml`.
///
/// # Errors
/// [`EpubError::NoPackage`] when no usable `full-path` is named.
pub(crate) fn rootfile(items: &[Item]) -> Result<String, EpubError> {
    let path = tags(items, "rootfile").find_map(|tag| tag.attr("full-path"));
    let path = path.ok_or(EpubError::NoPackage)?;
    resolve("", path)
        .map(|(path, _)| path)
        .map_err(|_| EpubError::NoPackage)
}

fn manifest_item(base: &str, tag: &Tag) -> Result<ManifestItem, EpubError> {
    let id = tag.attr("id").ok_or(EpubError::BadXml)?;
    let href = tag.attr("href").ok_or(EpubError::BadXml)?;
    let (path, _) = resolve(base, href)?;
    let properties = tag.attr("properties").unwrap_or_default();
    Ok(ManifestItem {
        id: id.to_owned(),
        path,
        media_type: tag.attr("media-type").unwrap_or_default().to_owned(),
        nav: properties.split_whitespace().any(|token| token == "nav"),
    })
}

/// Reads the package document found at `opf_path`.
///
/// # Errors
/// [`EpubError`] for a manifest entry without id or href, or one that leaves the archive.
pub(crate) fn package(items: &[Item], opf_path: &str) -> Result<Package, EpubError> {
    let base = dir_of(opf_path);
    let manifest = tags(items, "item")
        .map(|tag| manifest_item(base, tag))
        .collect::<Result<Vec<_>, _>>()?;
    let spine = tags(items, "itemref")
        .filter_map(|tag| tag.attr("idref").map(str::to_owned))
        .collect::<Vec<_>>();
    ensure(!spine.is_empty(), EpubError::NoSpine)?;
    Ok(Package {
        title: first_text(items, "title"),
        language: first_text(items, "language"),
        manifest,
        spine,
        ncx_id: tags(items, "spine")
            .find_map(|tag| tag.attr("toc"))
            .map(str::to_owned),
    })
}
