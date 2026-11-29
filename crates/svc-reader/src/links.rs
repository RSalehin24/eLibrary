//! How a reference inside a section turns into a package reference (reading-copy.md step 5).
//! The forms are `#fragment` (inside the section), `#section:<section_id>[#fragment]` and
//! `#resource:<sha256>`. The map returns its own forms unchanged, so sanitizing twice changes
//! nothing; a form that names no section or resource of this book is dropped, so a hostile EPUB
//! cannot make the package point anywhere it did not build.

use std::collections::HashMap;

use domain_html::LinkMap;
use uuid::Uuid;

use crate::epub_path::resolve;
use crate::resources::Resources;

const SECTION: &str = "#section:";
const RESOURCE: &str = "#resource:";
const LONGEST_FRAGMENT: usize = 128;
const UUID_TEXT: usize = 36;

/// The links of one section: its directory, the sections by archive path and the images.
pub struct Links<'a> {
    pub dir: &'a str,
    pub sections: &'a HashMap<String, Uuid>,
    pub resources: &'a Resources,
}

impl LinkMap for Links<'_> {
    fn rewrite(&self, reference: &str) -> Option<String> {
        rewrite_reference(self, reference)
    }
}

fn rewrite_reference(links: &Links<'_>, reference: &str) -> Option<String> {
    if let Some(rest) = reference.strip_prefix(SECTION) {
        return own_section(links, rest).then(|| reference.to_owned());
    }
    if let Some(id) = reference.strip_prefix(RESOURCE) {
        return links.resources.contains(id).then(|| reference.to_owned());
    }
    if let Some(fragment) = reference.strip_prefix('#') {
        return valid_fragment(fragment).then(|| reference.to_owned());
    }
    relative(links, reference)
}

/// True for `<uuid>` or `<uuid>#fragment` naming a section of this book.
fn own_section(links: &Links<'_>, rest: &str) -> bool {
    let (id, fragment) = rest.split_at_checked(UUID_TEXT).unwrap_or((rest, ""));
    let known = Uuid::parse_str(id).is_ok_and(|found| links.sections.values().any(|s| *s == found));
    known && (fragment.is_empty() || fragment.strip_prefix('#').is_some_and(valid_fragment))
}

/// A path relative to the section's directory: another section, or an image.
fn relative(links: &Links<'_>, reference: &str) -> Option<String> {
    let (path, fragment) = resolve(links.dir, reference).ok()?;
    let Some(id) = links.sections.get(&path) else {
        let image = links.resources.id_at(&path)?;
        return Some(format!("{RESOURCE}{image}"));
    };
    let anchor = fragment.filter(|text| valid_fragment(text));
    Some(anchor.map_or_else(
        || format!("{SECTION}{id}"),
        |text| format!("{SECTION}{id}#{text}"),
    ))
}

/// The same shape the sanitizer keeps for an `id`: a letter first, then letters, digits and
/// `_ - . :`.
fn valid_fragment(text: &str) -> bool {
    text.len() <= LONGEST_FRAGMENT
        && text.starts_with(|first: char| first.is_ascii_alphabetic())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.:".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(sections: &HashMap<String, Uuid>) -> Links<'_> {
        static NONE: std::sync::LazyLock<Resources> = std::sync::LazyLock::new(Resources::default);
        Links {
            dir: "OEBPS/text",
            sections,
            resources: &NONE,
        }
    }

    fn fixed_point(links: &Links<'_>, first: &str) -> bool {
        let once = links.rewrite(first);
        once.as_deref().and_then(|text| links.rewrite(text)) == once
    }

    fn book() -> HashMap<String, Uuid> {
        HashMap::from([
            ("OEBPS/text/ch2.xhtml".to_owned(), Uuid::from_u128(2)),
            ("OEBPS/ch1.xhtml".to_owned(), Uuid::from_u128(1)),
        ])
    }

    #[test]
    fn another_section_with_or_without_a_fragment_and_in_section_fragments() {
        let sections = book();
        let links = map(&sections);
        let two = Uuid::from_u128(2);
        assert_eq!(
            links.rewrite("ch2.xhtml#note-1").as_deref(),
            Some(format!("#section:{two}#note-1").as_str())
        );
        assert_eq!(
            links.rewrite("../ch1.xhtml").as_deref(),
            Some(format!("#section:{}", Uuid::from_u128(1)).as_str())
        );
        assert_eq!(links.rewrite("#n1").as_deref(), Some("#n1"));
        assert_eq!(
            links.rewrite("ch2.xhtml#1bad").as_deref(),
            Some(format!("#section:{two}").as_str())
        );
    }

    #[test]
    fn unknown_targets_and_foreign_forms_are_dropped() {
        let sections = book();
        let links = map(&sections);
        let dropped = [
            "missing.xhtml",
            "../../../etc/passwd",
            "ch2.xhtml?x=1",
            "#1bad",
            "#section:00000000-0000-0000-0000-0000000000ff",
            "#section:nonsense",
            "#resource:abc",
        ];
        assert!(dropped.iter().all(|text| links.rewrite(text).is_none()));
    }

    #[test]
    fn its_own_answers_map_to_themselves() {
        let sections = book();
        let links = map(&sections);
        assert!(
            ["ch2.xhtml#a", "ch2.xhtml", "#a"]
                .iter()
                .all(|text| fixed_point(&links, text))
        );
    }
}
