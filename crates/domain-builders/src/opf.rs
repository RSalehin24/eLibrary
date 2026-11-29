//! The package document (OPF) and `container.xml` (builder README, "Rules for the writer": OPF
//! complete with identifier, title, language, creators with roles, publisher, date, series, a
//! fixed `dcterms:modified` and the cover-image property). Pure; every text goes through `escape`.

use std::collections::BTreeSet;

use contracts_ids::{BookId, VersionId};
use domain_structure::section_id;
use domain_text::DisplayText;

use crate::xml::escape;

/// The role of a contributor (MARC relator code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Author,
    Translator,
    Editor,
    Compiler,
}

impl Role {
    fn code(self) -> &'static str {
        match self {
            Self::Author => "aut",
            Self::Translator => "trl",
            Self::Editor => "edt",
            Self::Compiler => "com",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Contributor {
    pub name: DisplayText,
    pub role: Role,
}

#[derive(Debug, Clone)]
pub struct Series {
    pub name: DisplayText,
    pub position: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct OpfMeta {
    pub identifier: String,
    pub title: DisplayText,
    pub language: String,
    pub contributors: Vec<Contributor>,
    pub publisher: Option<DisplayText>,
    /// `YYYY-MM-DD`, when known.
    pub date: Option<String>,
    pub series: Option<Series>,
    /// `YYYY-MM-DDThh:mm:ssZ`, fixed from the document, never the wall clock.
    pub modified: String,
}

#[derive(Debug, Clone)]
pub struct ManifestItem {
    pub id: String,
    pub href: String,
    pub media_type: String,
    /// `nav` or `cover-image`, when the item has that role.
    pub properties: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpfError {
    BadTimestamp(String),
    BadDate(String),
    EmptyLanguage,
    /// Two manifest items share an id.
    DuplicateId(String),
    /// The spine names an id that is not in the manifest.
    UnknownSpineId(String),
    EmptySpine,
    /// A manifest id or spine id that is not a plain XML name.
    BadId(String),
}

impl std::fmt::Display for OpfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadTimestamp(v) => write!(f, "bad dcterms:modified {v:?}"),
            Self::BadDate(v) => write!(f, "bad dc:date {v:?}"),
            Self::EmptyLanguage => f.write_str("empty language"),
            Self::DuplicateId(v) => write!(f, "manifest id {v:?} is repeated"),
            Self::UnknownSpineId(v) => write!(f, "spine id {v:?} is not in the manifest"),
            Self::EmptySpine => f.write_str("empty spine"),
            Self::BadId(v) => write!(f, "bad manifest id {v:?}"),
        }
    }
}

impl std::error::Error for OpfError {}

/// The `urn:uuid:` identifier of one version of a book: a version 5 UUID over the book id and
/// the version id, stable across rebuilds.
#[must_use]
pub fn identifier(book: BookId, version: VersionId) -> String {
    format!("urn:uuid:{}", section_id(book, &format!("epub:{version}")))
}

fn digits(text: &str, spec: &[(usize, usize)]) -> bool {
    spec.iter().all(|(from, to)| {
        text.get(*from..*to)
            .is_some_and(|d| d.chars().all(|c| c.is_ascii_digit()))
    })
}

fn is_timestamp(text: &str) -> bool {
    text.len() == 20
        && digits(
            text,
            &[(0, 4), (5, 7), (8, 10), (11, 13), (14, 16), (17, 19)],
        )
        && text.get(4..5) == Some("-")
        && text.get(7..8) == Some("-")
        && text.get(10..11) == Some("T")
        && text.get(13..14) == Some(":")
        && text.get(16..17) == Some(":")
        && text.ends_with('Z')
}

fn is_date(text: &str) -> bool {
    text.len() == 10
        && digits(text, &[(0, 4), (5, 7), (8, 10)])
        && text.get(4..5) == Some("-")
        && text.get(7..8) == Some("-")
}

fn is_xml_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn check_meta(meta: &OpfMeta) -> Result<(), OpfError> {
    if !is_timestamp(&meta.modified) {
        return Err(OpfError::BadTimestamp(meta.modified.clone()));
    }
    match meta.date.as_ref().filter(|d| !is_date(d)) {
        Some(date) => Err(OpfError::BadDate(date.clone())),
        None if meta.language.trim().is_empty() => Err(OpfError::EmptyLanguage),
        None => Ok(()),
    }
}

fn check_item(item: &ManifestItem, seen: &mut BTreeSet<String>) -> Result<(), OpfError> {
    if !is_xml_id(&item.id) {
        return Err(OpfError::BadId(item.id.clone()));
    }
    seen.insert(item.id.clone())
        .then_some(())
        .ok_or_else(|| OpfError::DuplicateId(item.id.clone()))
}

fn check(meta: &OpfMeta, items: &[ManifestItem], spine: &[String]) -> Result<(), OpfError> {
    check_meta(meta)?;
    let mut seen = BTreeSet::new();
    items
        .iter()
        .try_for_each(|item| check_item(item, &mut seen))?;
    if spine.is_empty() {
        return Err(OpfError::EmptySpine);
    }
    match spine.iter().find(|id| !seen.contains(id.as_str())) {
        Some(id) => Err(OpfError::UnknownSpineId(id.clone())),
        None => Ok(()),
    }
}

fn contributor_xml(index: usize, who: &Contributor) -> String {
    let element = if who.role == Role::Author {
        "dc:creator"
    } else {
        "dc:contributor"
    };
    let id = format!("c{}", index + 1);
    let name = escape(who.name.as_str());
    let code = who.role.code();
    format!(
        "<{element} id=\"{id}\">{name}</{element}><meta refines=\"#{id}\" property=\"role\" scheme=\"marc:relators\">{code}</meta>"
    )
}

fn series_xml(series: &Series) -> String {
    let position = series.position.map_or_else(String::new, |p| {
        format!("<meta refines=\"#series\" property=\"group-position\">{p}</meta>")
    });
    format!(
        "<meta property=\"belongs-to-collection\" id=\"series\">{}</meta><meta refines=\"#series\" property=\"collection-type\">series</meta>{position}",
        escape(series.name.as_str())
    )
}

fn metadata_xml(meta: &OpfMeta) -> String {
    let contributors: String = meta
        .contributors
        .iter()
        .enumerate()
        .map(|(i, c)| contributor_xml(i, c))
        .collect();
    let publisher = meta.publisher.as_ref().map_or_else(String::new, |p| {
        format!("<dc:publisher>{}</dc:publisher>", escape(p.as_str()))
    });
    let date = meta
        .date
        .as_ref()
        .map_or_else(String::new, |d| format!("<dc:date>{}</dc:date>", escape(d)));
    let series = meta.series.as_ref().map_or_else(String::new, series_xml);
    format!(
        "<metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:identifier id=\"book-id\">{}</dc:identifier><dc:title>{}</dc:title><dc:language>{}</dc:language>{contributors}{publisher}{date}{series}<meta property=\"dcterms:modified\">{}</meta></metadata>",
        escape(&meta.identifier),
        escape(meta.title.as_str()),
        escape(&meta.language),
        escape(&meta.modified)
    )
}

fn item_xml(item: &ManifestItem) -> String {
    let properties = item
        .properties
        .map_or_else(String::new, |p| format!(" properties=\"{p}\""));
    format!(
        "<item id=\"{}\" href=\"{}\" media-type=\"{}\"{properties}/>",
        escape(&item.id),
        escape(&item.href),
        escape(&item.media_type)
    )
}

/// The package document. `spine` lists manifest ids in reading order; the NCX item (id `ncx`)
/// is the spine's `toc` when the manifest has it.
///
/// # Errors
/// [`OpfError`] for a malformed timestamp or date, an empty language, repeated or malformed ids
/// and a spine that is empty or names an unknown id.
pub fn opf(meta: &OpfMeta, items: &[ManifestItem], spine: &[String]) -> Result<String, OpfError> {
    check(meta, items, spine)?;
    let manifest: String = items.iter().map(item_xml).collect();
    let refs: String = spine
        .iter()
        .map(|id| ["<itemref idref=\"", &escape(id), "\"/>"].concat())
        .collect();
    let toc = if items.iter().any(|i| i.id == "ncx") {
        " toc=\"ncx\""
    } else {
        ""
    };
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"book-id\" xml:lang=\"{}\">{}<manifest>{manifest}</manifest><spine{toc}>{refs}</spine></package>\n",
        escape(&meta.language),
        metadata_xml(meta)
    ))
}

/// `META-INF/container.xml`, pointing at the package document.
#[must_use]
pub fn container_xml(opf_path: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\"><rootfiles><rootfile full-path=\"{}\" media-type=\"application/oebps-package+xml\"/></rootfiles></container>\n",
        escape(opf_path)
    )
}
