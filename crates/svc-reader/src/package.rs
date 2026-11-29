//! The reading package: one JSON file per copy, the body of the reader's whole-book response
//! (planning/07-contracts/http/reader.md). Pure and deterministic: the bytes depend only on the
//! EPUB and [`PARSER_VERSION`] (REQ-RDR-002), so two builds hash the same.

use serde::Serialize;
use uuid::Uuid;

use crate::epub::Structure;
use crate::sections::{Body, Section};
use crate::text_layer::utf16_len;

/// Bumped by any change that alters the package for the same EPUB; it triggers rebuilds.
pub const PARSER_VERSION: u32 = 1;

/// Language of a book whose EPUB names none.
const UNDETERMINED: &str = "und";

/// The finished package and the facts the copy row stores about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub bytes: Vec<u8>,
    pub title: String,
    pub language: String,
    pub section_count: usize,
}

/// Which copy the package is for, and what its title falls back to.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    pub book: Uuid,
    pub version: Uuid,
    /// Used when the EPUB has no title.
    pub fallback_title: &'a str,
}

#[derive(Serialize)]
struct File<'a> {
    book_id: Uuid,
    version_id: Uuid,
    parser_version: u32,
    manifest: Manifest<'a>,
    toc: Vec<Entry>,
    chapters: Vec<Chapter<'a>>,
    resources: Vec<Image>,
}

#[derive(Serialize)]
struct Manifest<'a> {
    title: &'a str,
    language: &'a str,
    direction: &'static str,
    sections: Vec<Info<'a>>,
}

#[derive(Serialize)]
struct Info<'a> {
    id: Uuid,
    title: &'a str,
    html_bytes: usize,
    text_utf16: usize,
}

#[derive(Serialize)]
struct Entry {
    title: String,
    section_id: Option<Uuid>,
    fragment: Option<String>,
    depth: u8,
}

#[derive(Serialize)]
struct Chapter<'a> {
    id: Uuid,
    title: &'a str,
    html: &'a str,
}

#[derive(Serialize)]
struct Image {
    id: String,
    media_type: &'static str,
    sha256: String,
    data: String,
}

/// Assembles the package of one copy.
///
/// # Errors
/// The JSON writer failed (not expected for these types).
pub fn assemble(
    subject: Subject<'_>,
    structure: &Structure,
    body: &Body,
) -> Result<Package, serde_json::Error> {
    let (title, language) = names(structure, subject.fallback_title);
    let titles: Vec<&str> = body
        .sections
        .iter()
        .map(|section| chapter_title(structure, section))
        .collect();
    let file = File {
        book_id: subject.book,
        version_id: subject.version,
        parser_version: PARSER_VERSION,
        manifest: Manifest {
            title,
            language,
            direction: direction(language),
            sections: infos(body, &titles),
        },
        toc: entries(structure, body),
        chapters: chapters(body, &titles),
        resources: images(body),
    };
    Ok(Package {
        bytes: serde_json::to_vec(&file)?,
        title: title.to_owned(),
        language: language.to_owned(),
        section_count: body.sections.len(),
    })
}

/// The title and language of the book, with the fallbacks for an EPUB that names none.
fn names<'a>(structure: &'a Structure, fallback_title: &'a str) -> (&'a str, &'a str) {
    let present = |text: &'a str| Some(text.trim()).filter(|trimmed| !trimmed.is_empty());
    (
        present(&structure.title).unwrap_or(fallback_title),
        present(&structure.language).unwrap_or(UNDETERMINED),
    )
}

/// The label of the contents entry that opens the section, else the first entry in it.
fn chapter_title<'a>(structure: &'a Structure, section: &Section) -> &'a str {
    let mut in_section = structure
        .toc
        .iter()
        .filter(|entry| entry.path == section.path);
    let first = in_section.next();
    let whole = std::iter::once(first)
        .flatten()
        .chain(in_section)
        .find(|entry| entry.fragment.is_none());
    whole.or(first).map_or("", |entry| entry.title.as_str())
}

fn infos<'a>(body: &'a Body, titles: &[&'a str]) -> Vec<Info<'a>> {
    body.sections
        .iter()
        .zip(titles)
        .map(|(section, title)| Info {
            id: section.id,
            title,
            html_bytes: section.html.as_str().len(),
            text_utf16: utf16_len(&section.text),
        })
        .collect()
}

fn chapters<'a>(body: &'a Body, titles: &[&'a str]) -> Vec<Chapter<'a>> {
    body.sections
        .iter()
        .zip(titles)
        .map(|(section, title)| Chapter {
            id: section.id,
            title,
            html: section.html.as_str(),
        })
        .collect()
}

fn entries(structure: &Structure, body: &Body) -> Vec<Entry> {
    structure
        .toc
        .iter()
        .map(|entry| Entry {
            title: entry.title.clone(),
            section_id: body
                .sections
                .iter()
                .find(|section| section.path == entry.path)
                .map(|section| section.id),
            fragment: entry.fragment.clone(),
            depth: entry.depth,
        })
        .collect()
}

fn images(body: &Body) -> Vec<Image> {
    body.resources
        .iter()
        .map(|resource| Image {
            id: resource.id.clone(),
            media_type: resource.media_type,
            sha256: resource.id.clone(),
            data: base64(&resource.bytes),
        })
        .collect()
}

/// Right-to-left for the languages that need it, else left-to-right.
fn direction(language: &str) -> &'static str {
    let primary = language
        .split('-')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(
        primary.as_str(),
        "ar" | "fa" | "he" | "ur" | "ps" | "sd" | "yi" | "dv"
    ) {
        "rtl"
    } else {
        "ltr"
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard Base64 (RFC 4648) with padding.
fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let [a, b, c] = [0, 1, 2].map(|at| group.get(at).copied());
        let value = u32::from(a.unwrap_or(0)) << 16
            | u32::from(b.unwrap_or(0)) << 8
            | u32::from(c.unwrap_or(0));
        out.push(sextet(value >> 18));
        out.push(sextet(value >> 12));
        out.push(sextet_or_pad(value >> 6, b.is_some()));
        out.push(sextet_or_pad(value, c.is_some()));
    }
    out
}

fn sextet_or_pad(value: u32, present: bool) -> char {
    if present { sextet(value) } else { '=' }
}

fn sextet(value: u32) -> char {
    let index = usize::try_from(value & 63).unwrap_or(0);
    ALPHABET.get(index).copied().map_or('A', char::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_4648_vectors() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        assert!(
            vectors
                .iter()
                .all(|(plain, coded)| base64(plain.as_bytes()) == *coded)
        );
        assert_eq!(base64(&[0xFF, 0xFE, 0xFD]), "//79");
    }

    #[test]
    fn right_to_left_languages_are_marked() {
        assert_eq!(direction("bn"), "ltr");
        assert_eq!(direction("en-GB"), "ltr");
        assert_eq!(direction("AR"), "rtl");
        assert_eq!(direction("fa-IR"), "rtl");
        assert_eq!(direction(""), "ltr");
    }
}
