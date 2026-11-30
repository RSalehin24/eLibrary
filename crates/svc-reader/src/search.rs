//! In-book search (reader contract, "Opening and the book"; REQ-RDR-023, D-127): a query is
//! looked for in the text layer of every section of the opened version's reading package, and a
//! hit is the section, a snippet and the UTF-16 offset of the match in that section's text layer,
//! the same coordinate anchors use. Matching ignores case and nothing else: Bengali letters are
//! compared as written after NFC.

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::text_layer::text_layer;

/// Most hits one search returns.
pub const MAX_HITS: usize = 50;
/// Longest query, in characters (my choice, not in the limits table).
pub const MAX_QUERY: usize = 100;
/// Characters of context kept on each side of a hit.
const CONTEXT: usize = 40;

/// One match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hit {
    pub section_id: Uuid,
    pub snippet: String,
    /// UTF-16 code units from the start of the section's text layer.
    pub offset: usize,
}

/// Why a package could not be searched.
#[derive(Debug, thiserror::Error)]
#[error("the package is not a reading package")]
pub struct NotAPackage;

#[derive(Deserialize)]
struct Package {
    chapters: Vec<Chapter>,
}

#[derive(Deserialize)]
struct Chapter {
    id: Uuid,
    html: String,
}

/// The query as it is matched: trimmed, NFC; `None` when it is empty or too long.
#[must_use]
pub fn clean_query(raw: &str) -> Option<String> {
    let text: String = raw.trim().nfc().collect();
    let length = text.chars().count();
    (1..=MAX_QUERY).contains(&length).then_some(text)
}

/// Lower-cases a character only when that keeps it one character, so offsets stay aligned.
fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// Up to `limit` non-overlapping matches of `query` in the sections of `package` (the reading
/// package's JSON), in reading order.
///
/// # Errors
/// [`NotAPackage`] when the bytes are not a reading package.
pub fn search(package: &[u8], query: &str, limit: usize) -> Result<Vec<Hit>, NotAPackage> {
    let parsed: Package = serde_json::from_slice(package).map_err(|_| NotAPackage)?;
    let needle: Vec<char> = query.chars().map(fold).collect();
    let mut hits = Vec::new();
    for chapter in &parsed.chapters {
        let room = limit.saturating_sub(hits.len());
        hits.extend(in_section(chapter, &needle, room));
    }
    Ok(hits)
}

fn in_section(chapter: &Chapter, needle: &[char], room: usize) -> Vec<Hit> {
    let text: Vec<char> = text_layer(&chapter.html).chars().collect();
    let folded: Vec<char> = text.iter().map(|c| fold(*c)).collect();
    let last = folded.len().saturating_sub(needle.len());
    let starts = (0..=last)
        .filter(|at| folded.get(*at..*at + needle.len()) == Some(needle))
        .fold(Vec::new(), |mut kept, at| {
            keep_apart(&mut kept, at, needle.len());
            kept
        });
    starts
        .into_iter()
        .take(room)
        .map(|at| hit_at(chapter.id, &text, (at, needle.len())))
        .collect()
}

/// Keeps `at` only when it starts after the previous kept match ended, so matches never overlap.
fn keep_apart(kept: &mut Vec<usize>, at: usize, length: usize) {
    if kept.last().is_none_or(|last| at >= last + length) {
        kept.push(at);
    }
}

fn hit_at(section: Uuid, text: &[char], (at, length): (usize, usize)) -> Hit {
    let start = at.saturating_sub(CONTEXT);
    let end = (at + length + CONTEXT).min(text.len());
    let snippet: String = text
        .get(start..end)
        .unwrap_or_default()
        .iter()
        .map(|c| if *c == '\n' { ' ' } else { *c })
        .collect();
    let offset = text
        .get(..at)
        .unwrap_or_default()
        .iter()
        .map(|c| c.len_utf16())
        .sum();
    Hit {
        section_id: section,
        snippet: snippet.trim().to_owned(),
        offset,
    }
}

/// Decodes `%XX` and `+` of a query-string value; `None` for a bad escape or non-UTF-8 bytes.
#[must_use]
pub fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let (byte, used) = decode_at(bytes, index)?;
        out.push(byte);
        index += used;
    }
    String::from_utf8(out).ok()
}

/// The byte at `index` after decoding and how many input bytes it used.
fn decode_at(bytes: &[u8], index: usize) -> Option<(u8, usize)> {
    match bytes.get(index)? {
        b'+' => Some((b' ', 1)),
        b'%' => {
            let pair = bytes.get(index + 1..index + 3)?;
            let text = std::str::from_utf8(pair).ok()?;
            Some((u8::from_str_radix(text, 16).ok()?, 3))
        }
        other => Some((*other, 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTION: &str = "00000000-0000-7000-8000-0000000000e1";

    fn package(html: &str) -> Vec<u8> {
        serde_json::json!({"chapters": [{"id": SECTION, "title": "t", "html": html}]})
            .to_string()
            .into_bytes()
    }

    #[test]
    fn a_hit_has_its_utf16_offset_in_the_text_layer() {
        let html = "<p>আমি বাংলায় গান গাই</p><p>আমি তোমায় ভালোবাসি</p>";
        let hits = search(&package(html), "আমি", 10).unwrap_or_default();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits.first().map(|h| h.offset), Some(0));
        let layer = text_layer(html);
        let second = layer
            .find("আমি তোমায়")
            .map(|byte| layer[..byte].encode_utf16().count());
        assert_eq!(hits.get(1).map(|h| h.offset), second);
    }

    #[test]
    fn case_is_ignored_and_matches_do_not_overlap() {
        let hits = search(&package("<p>Aaaa</p>"), "AA", 10).unwrap_or_default();
        assert_eq!(hits.iter().map(|h| h.offset).collect::<Vec<_>>(), [0, 2]);
    }

    #[test]
    fn the_limit_holds_and_a_snippet_is_one_trimmed_line() {
        let html = format!("<p>{}</p>", "ক ".repeat(200));
        let hits = search(&package(&html), "ক", 5).unwrap_or_default();
        assert_eq!(hits.len(), 5);
        assert!(
            hits.iter()
                .all(|h| !h.snippet.contains('\n') && h.snippet.chars().count() <= 2 * CONTEXT + 1)
        );
    }

    #[test]
    fn queries_are_cleaned_and_bounded() {
        assert_eq!(clean_query("  আমি "), Some("আমি".to_owned()));
        assert_eq!(clean_query("   "), None);
        assert_eq!(clean_query(&"x".repeat(MAX_QUERY + 1)), None);
        assert!(clean_query(&"x".repeat(MAX_QUERY)).is_some());
    }

    #[test]
    fn percent_decoding_handles_utf8_plus_and_bad_escapes() {
        assert_eq!(
            percent_decode("%E0%A6%86%E0%A6%AE%E0%A6%BF+x"),
            Some("আমি x".to_owned())
        );
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("%E0%A6"), None);
        assert_eq!(percent_decode("%"), None);
    }

    #[test]
    fn something_that_is_not_a_package_is_refused() {
        assert!(search(b"nope", "x", 1).is_err());
        assert!(search(b"{}", "x", 1).is_err());
    }
}
