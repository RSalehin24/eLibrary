//! Reads `manifest.json` of the scrape cache (acquisition README, "Scrape manifest") into the
//! composer's `Manifest`. Strict: a wrong type, a missing field or an unknown key is an error,
//! so a manifest written by a different version never half-loads.

use contracts_ids::BookId;
use domain_classify::Hints;
use domain_compose::{LeafState, Manifest, PageEntry};
use domain_structure::TocEntry;
use domain_text::DisplayText;
use serde_json::{Map, Value};
use uuid::Uuid;

/// The only manifest version this reader knows.
pub const VERSION: u64 = 1;
/// Largest manifest file read (the contents of 5,000 pages with their titles).
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Most contents entries and most chapter pages a manifest may list.
pub const MAX_ENTRIES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    #[error("the manifest is larger than {MAX_BYTES} bytes")]
    TooLarge,
    #[error("the manifest is not valid JSON")]
    NotJson,
    #[error("the manifest version is not {VERSION}")]
    Version,
    #[error("field `{0}` is missing or has the wrong type")]
    Field(&'static str),
    #[error("unknown field `{0}`")]
    Unknown(String),
    #[error("the manifest lists more than {MAX_ENTRIES} entries")]
    TooMany,
    #[error("the state `{0}` is not known")]
    State(String),
}

fn object<'a>(
    value: &'a Value,
    (name, allowed): (&'static str, &[&str]),
) -> Result<&'a Map<String, Value>, ManifestError> {
    let map = value.as_object().ok_or(ManifestError::Field(name))?;
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(extra) => Err(ManifestError::Unknown(extra.clone())),
        None => Ok(map),
    }
}

fn text<'a>(map: &'a Map<String, Value>, key: &'static str) -> Result<&'a str, ManifestError> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or(ManifestError::Field(key))
}

fn list<'a>(
    map: &'a Map<String, Value>,
    key: &'static str,
) -> Result<&'a Vec<Value>, ManifestError> {
    let items = map
        .get(key)
        .and_then(Value::as_array)
        .ok_or(ManifestError::Field(key))?;
    if items.len() > MAX_ENTRIES {
        return Err(ManifestError::TooMany);
    }
    Ok(items)
}

fn state(name: &str) -> Result<LeafState, ManifestError> {
    match name {
        "text" => Ok(LeafState::Text),
        "empty_at_source" => Ok(LeafState::EmptyAtSource),
        "locked" => Ok(LeafState::Locked),
        "unreachable" => Ok(LeafState::Unreachable),
        other => Err(ManifestError::State(other.to_owned())),
    }
}

fn page(value: &Value) -> Result<PageEntry, ManifestError> {
    let map = object(value, ("page", &["url_key", "sha256", "state"]))?;
    Ok(PageEntry {
        url_key: text(map, "url_key")?.to_owned(),
        sha256: text(map, "sha256")?.to_owned(),
        state: state(text(map, "state")?)?,
    })
}

fn toc_entry(value: &Value) -> Result<TocEntry, ManifestError> {
    let map = object(value, ("toc", &["path", "title", "depth"]))?;
    let depth = map
        .get("depth")
        .and_then(Value::as_u64)
        .and_then(|d| u8::try_from(d).ok())
        .ok_or(ManifestError::Field("depth"))?;
    Ok(TocEntry {
        path: text(map, "path")?.to_owned(),
        title: DisplayText::new(text(map, "title")?),
        depth,
    })
}

fn hints(value: &Value) -> Result<Hints, ManifestError> {
    let map = object(value, ("hints", &["title", "author"]))?;
    let optional = |key: &'static str| match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(DisplayText::new(s))),
        Some(_) => Err(ManifestError::Field(key)),
    };
    Ok(Hints {
        title: optional("title")?,
        author: optional("author")?,
    })
}

fn entries<T>(
    map: &Map<String, Value>,
    key: &'static str,
    read: fn(&Value) -> Result<T, ManifestError>,
) -> Result<Vec<T>, ManifestError> {
    list(map, key)?.iter().map(read).collect()
}

/// Reads a manifest file's bytes.
///
/// # Errors
/// [`ManifestError`] for anything but a well-formed manifest of version 1.
pub fn parse(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    if bytes.len() > MAX_BYTES {
        return Err(ManifestError::TooLarge);
    }
    let root: Value = serde_json::from_slice(bytes).map_err(|_| ManifestError::NotJson)?;
    let keys = ["version", "book", "landing", "toc", "pages", "hints"];
    let map = object(&root, ("manifest", &keys))?;
    if map.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Err(ManifestError::Version);
    }
    let book = Uuid::parse_str(text(map, "book")?).map_err(|_| ManifestError::Field("book"))?;
    let landing = page(map.get("landing").ok_or(ManifestError::Field("landing"))?)?;
    let hints = hints(map.get("hints").ok_or(ManifestError::Field("hints"))?)?;
    Ok(Manifest {
        book: BookId::from_uuid(book),
        landing,
        toc: entries(map, "toc", toc_entry)?,
        pages: entries(map, "pages", page)?,
        hints,
    })
}

fn state_name(state: LeafState) -> &'static str {
    match state {
        LeafState::Text => "text",
        LeafState::EmptyAtSource => "empty_at_source",
        LeafState::Locked => "locked",
        LeafState::Unreachable => "unreachable",
    }
}

fn page_json(page: &PageEntry) -> Value {
    serde_json::json!({
        "url_key": page.url_key,
        "sha256": page.sha256,
        "state": state_name(page.state),
    })
}

fn toc_json(entry: &TocEntry) -> Value {
    serde_json::json!({
        "path": entry.path,
        "title": entry.title.as_str(),
        "depth": entry.depth,
    })
}

/// Writes a manifest as the bytes [`parse`] reads: version 1, object keys in sorted order, so the
/// same manifest always gives the same file.
#[must_use]
pub fn render(manifest: &Manifest) -> Vec<u8> {
    let hint = |text: &Option<DisplayText>| text.as_ref().map(|t| t.as_str().to_owned());
    let root = serde_json::json!({
        "version": VERSION,
        "book": manifest.book.as_uuid().to_string(),
        "landing": page_json(&manifest.landing),
        "toc": manifest.toc.iter().map(toc_json).collect::<Vec<_>>(),
        "pages": manifest.pages.iter().map(page_json).collect::<Vec<_>>(),
        "hints": {"title": hint(&manifest.hints.title), "author": hint(&manifest.hints.author)},
    });
    serde_json::to_vec(&root).unwrap_or_default()
}
