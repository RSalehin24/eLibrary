//! Sections of a reading copy (reading-copy.md steps 3 to 7): every spine document read from the
//! archive, reduced to its body, sanitized with its links rewritten, with its text layer, plus
//! the images the sections actually use. Pure over the EPUB bytes, so two runs agree.

use std::collections::{HashMap, HashSet};

use domain_html::{MAX_SECTION_BYTES, SafeHtml, SanitizeError, sanitize_reading};
use uuid::Uuid;

use crate::epub::Structure;
use crate::epub_error::EpubError;
use crate::epub_path::dir_of;
use crate::epub_zip::{Archive, Limits};
use crate::links::Links;
use crate::resources::{Resource, Resources, collect};
use crate::section_id::section_id;
use crate::text_layer::text_layer;
use crate::xhtml::body_fragment;

const RESOURCE_MARK: &str = "#resource:";
const HASH_TEXT: usize = 64;

/// One chapter of the reading copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub id: Uuid,
    /// The archive path it came from.
    pub path: String,
    pub html: SafeHtml,
    /// The text layer of `html` (D-127).
    pub text: String,
}

/// The sections in reading order and the images they use, in id order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub sections: Vec<Section>,
    pub resources: Vec<Resource>,
}

/// Builds the body of the reading copy of `book` from the EPUB bytes and their structure.
///
/// # Errors
/// [`EpubError`] for an unreadable archive, a spine document that is not UTF-8 or passes the
/// section size limit, or images over their total limit.
pub fn build_body(book: Uuid, bytes: &[u8], structure: &Structure) -> Result<Body, EpubError> {
    let mut archive = Archive::open(bytes, Limits::default())?;
    let resources = collect(&mut archive, &structure.manifest)?;
    let ids = section_ids(book, &structure.spine);
    let mut sections = Vec::with_capacity(structure.spine.len());
    let mut seen = HashSet::new();
    for path in structure
        .spine
        .iter()
        .filter(|path| seen.insert(path.as_str()))
    {
        sections.push(section(&mut archive, (path, &ids, &resources))?);
    }
    let used = used_resources(&sections);
    Ok(Body {
        resources: resources.only(used.iter().map(String::as_str)),
        sections,
    })
}

fn section_ids(book: Uuid, spine: &[String]) -> HashMap<String, Uuid> {
    spine
        .iter()
        .map(|path| (path.clone(), section_id(book, path)))
        .collect()
}

fn section(
    archive: &mut Archive<'_>,
    (path, ids, resources): (&str, &HashMap<String, Uuid>, &Resources),
) -> Result<Section, EpubError> {
    let raw = archive.read(path, MAX_SECTION_BYTES as u64)?;
    let document = String::from_utf8(raw).map_err(|_| EpubError::BadXml)?;
    let links = Links {
        dir: dir_of(path),
        sections: ids,
        resources,
    };
    let html = sanitize_reading(&body_fragment(&document), &links).map_err(too_large)?;
    let id = ids.get(path).copied().ok_or(EpubError::BadReference)?;
    Ok(Section {
        id,
        path: path.to_owned(),
        text: text_layer(html.as_str()),
        html,
    })
}

fn too_large(error: SanitizeError) -> EpubError {
    match error {
        SanitizeError::TooLarge => EpubError::TooLarge,
    }
}

/// The image ids that appear as `#resource:<sha256>` in any section.
fn used_resources(sections: &[Section]) -> HashSet<String> {
    sections
        .iter()
        .flat_map(|section| resource_ids(section.html.as_str()))
        .map(str::to_owned)
        .collect()
}

fn resource_ids(html: &str) -> Vec<&str> {
    html.match_indices(RESOURCE_MARK)
        .filter_map(|(at, mark)| html.get(at + mark.len()..at + mark.len() + HASH_TEXT))
        .collect()
}
