//! Reads an XML document into a flat list of items so the package, navigation and NCX readers
//! stay small. No DTD is processed, so external entities are never fetched or expanded.

use quick_xml::Reader;
use quick_xml::XmlVersion;
use quick_xml::events::attributes::Attribute;
use quick_xml::events::{BytesRef, BytesStart, Event};

use crate::epub_error::{EpubError, ensure};

/// The most items one document may produce.
const MAX_ITEMS: usize = 500_000;

/// An opening or empty tag: local name and attributes by local name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tag {
    pub name: String,
    pub attrs: Vec<(String, String)>,
}

impl Tag {
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Item {
    Open(Tag),
    Empty(Tag),
    Close(String),
    Text(String),
}

fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or_default().to_owned()
}

fn pair(
    attribute: Result<Attribute<'_>, quick_xml::events::attributes::AttrError>,
) -> Result<(String, String), EpubError> {
    let attribute = attribute.map_err(|_| EpubError::BadXml)?;
    let value = attribute
        .normalized_value(XmlVersion::Explicit1_0)
        .map_or_else(
            |_| attribute.value.to_string(),
            std::borrow::Cow::into_owned,
        );
    Ok((local(attribute.key.as_ref()), value))
}

fn tag_of(start: &BytesStart<'_>) -> Result<Tag, EpubError> {
    let attrs = start
        .attributes()
        .map(pair)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Tag {
        name: local(start.name().as_ref()),
        attrs,
    })
}

/// The text an entity or character reference stands for; unknown entities give a space.
fn resolved(reference: &BytesRef<'_>) -> String {
    if let Ok(Some(character)) = reference.resolve_char_ref() {
        return character.to_string();
    }
    let name: &str = reference;
    match name {
        "amp" => "&".to_owned(),
        "lt" => "<".to_owned(),
        "gt" => ">".to_owned(),
        "quot" => "\"".to_owned(),
        "apos" => "'".to_owned(),
        _ => " ".to_owned(),
    }
}

/// Adds to the previous text item, so a reference inside a sentence does not split it.
fn append_text(out: &mut Vec<Item>, text: &str) {
    match out.last_mut() {
        Some(Item::Text(last)) => last.push_str(text),
        _ => out.push(Item::Text(text.to_owned())),
    }
}

fn record(out: &mut Vec<Item>, event: Event<'_>) -> Result<(), EpubError> {
    match event {
        Event::Start(start) => out.push(Item::Open(tag_of(&start)?)),
        Event::Empty(start) => out.push(Item::Empty(tag_of(&start)?)),
        Event::End(end) => out.push(Item::Close(local(end.name().as_ref()))),
        Event::Text(text) => append_text(out, &text),
        Event::CData(data) => append_text(out, &data),
        Event::GeneralRef(reference) => append_text(out, &resolved(&reference)),
        Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) | Event::Eof => {}
    }
    Ok(())
}

fn next(reader: &mut Reader<&[u8]>, out: &mut Vec<Item>) -> Result<bool, EpubError> {
    let event = reader.read_event().map_err(|_| EpubError::BadXml)?;
    let done = matches!(event, Event::Eof);
    record(out, event)?;
    ensure(out.len() <= MAX_ITEMS, EpubError::BadXml)?;
    Ok(done)
}

/// Text items trimmed; empty ones dropped.
fn tidy(items: Vec<Item>) -> Vec<Item> {
    items
        .into_iter()
        .filter_map(|item| match item {
            Item::Text(text) => {
                let trimmed = text.trim();
                (!trimmed.is_empty()).then(|| Item::Text(trimmed.to_owned()))
            }
            other @ (Item::Open(_) | Item::Empty(_) | Item::Close(_)) => Some(other),
        })
        .collect()
}

/// Parses the document.
///
/// # Errors
/// [`EpubError::BadXml`] for malformed XML or an oversized document.
pub(crate) fn items(bytes: &[u8]) -> Result<Vec<Item>, EpubError> {
    let mut reader = Reader::from_reader(bytes);
    let mut out = Vec::new();
    while !next(&mut reader, &mut out)? {}
    Ok(tidy(out))
}
