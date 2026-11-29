//! The structure of an EPUB: package metadata, the spine as archive paths and the table of
//! contents. Pure over the EPUB bytes (REQ-RDR-002): same input, same output.

use crate::epub_error::{EpubError, ensure};
use crate::epub_opf::{Package, package, rootfile};
use crate::epub_toc::{TocEntry, nav, ncx};
use crate::epub_xml::{Item, items};
use crate::epub_zip::{Archive, Limits};

/// Largest `container.xml`, package or navigation document we read.
const DOCUMENT_CAP: u64 = 8 * 1024 * 1024;
const NCX_TYPE: &str = "application/x-dtbncx+xml";

pub use crate::epub_opf::ManifestItem;

/// What the build needs to know about an EPUB before it reads any section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Structure {
    /// May be empty: the build then falls back to catalog's title.
    pub title: String,
    pub language: String,
    pub opf_path: String,
    pub manifest: Vec<ManifestItem>,
    /// Archive paths of the XHTML spine documents, in reading order.
    pub spine: Vec<String>,
    pub toc: Vec<TocEntry>,
}

fn document(archive: &mut Archive<'_>, path: &str) -> Result<Vec<Item>, EpubError> {
    items(&archive.read(path, DOCUMENT_CAP)?)
}

fn is_xhtml(media_type: &str) -> bool {
    media_type == "application/xhtml+xml" || media_type == "text/html"
}

fn spine_paths(archive: &Archive<'_>, package: &Package) -> Result<Vec<String>, EpubError> {
    let paths = package
        .spine
        .iter()
        .filter_map(|id| package.manifest.iter().find(|item| &item.id == id))
        .filter(|item| is_xhtml(&item.media_type))
        .map(|item| {
            ensure(archive.contains(&item.path), EpubError::BadReference)
                .map(|()| item.path.clone())
        })
        .collect::<Result<Vec<_>, _>>()?;
    ensure(!paths.is_empty(), EpubError::NoSpine)?;
    Ok(paths)
}

fn contents(archive: &mut Archive<'_>, package: &Package) -> Result<Vec<TocEntry>, EpubError> {
    if let Some(nav_item) = package.manifest.iter().find(|item| item.nav) {
        return Ok(nav(&document(archive, &nav_item.path)?, &nav_item.path));
    }
    let ncx_item = package.manifest.iter().find(|item| {
        package.ncx_id.as_deref() == Some(item.id.as_str()) || item.media_type == NCX_TYPE
    });
    match ncx_item {
        Some(found) => Ok(ncx(&document(archive, &found.path)?, &found.path)),
        None => Ok(Vec::new()),
    }
}

/// Opens the EPUB and reads its structure.
///
/// # Errors
/// [`EpubError`] for a broken or unsafe archive, a missing or malformed package, an empty spine
/// or a reference that leaves the archive.
pub fn parse(bytes: &[u8], limits: Limits) -> Result<Structure, EpubError> {
    let mut archive = Archive::open(bytes, limits)?;
    let container =
        document(&mut archive, "META-INF/container.xml").map_err(|_| EpubError::NoPackage)?;
    let opf_path = rootfile(&container)?;
    let package = package(&document(&mut archive, &opf_path)?, &opf_path)?;
    let spine = spine_paths(&archive, &package)?;
    let toc = contents(&mut archive, &package)?;
    Ok(Structure {
        title: package.title,
        language: package.language,
        opf_path,
        manifest: package.manifest,
        spine,
        toc,
    })
}
