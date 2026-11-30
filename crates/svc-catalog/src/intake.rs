//! The metadata of a gate-passing build (`POST /internal/books/{id}/versions`, REQ-CAT-022),
//! parsed once into checked values. The artifacts are named by the hashes ingestion staged before
//! the call (D-121); their bytes are checked by `cover`, `epub` and `preview`, not here.

use domain_text::{DisplayText, ExactKey, FuzzyKey};
use serde::Deserialize;

use crate::blobs::BlobId;
use crate::slug::SlugParam;

// why: the schema bounds title (500) and agent names (300); the other text limits are my choice
// and are not yet in the limits table (STATUS "Not verified").
const MAX_TITLE: usize = 500;
const MAX_SHORT_TEXT: usize = 500;
const MAX_SUMMARY: usize = 10_000;
const MAX_NAME: usize = 300;
const MAX_CREDITS: usize = 100;
const MAX_BUILDER_VERSION: usize = 100;
const MAX_REQUEST_ID: usize = 200;
/// Longest source URL kept (my choice, not in the limits table).
const MAX_SOURCE_URL: usize = 2_048;

/// The request body as sent; unknown fields are refused so a misspelt field never goes unnoticed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishBody {
    build_hash: String,
    source_hash: String,
    builder_version: String,
    ingestion_request_id: Option<String>,
    /// The canonical source URL and its key (SHA-256 of it, hex); both or neither.
    source_url: Option<String>,
    source_key: Option<String>,
    slug: String,
    title: String,
    subtitle: Option<String>,
    language: String,
    edition_label: Option<String>,
    summary: Option<String>,
    preview_chars: u32,
    credits: Vec<CreditBody>,
    epub_sha256: String,
    cover_sha256: Option<String>,
    preview_sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreditBody {
    pub(crate) role: String,
    pub(crate) name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Writer,
    Translator,
    Editor,
    Compiler,
    Illustrator,
    CoverArtist,
    Publisher,
}

impl Role {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "writer" => Self::Writer,
            "translator" => Self::Translator,
            "editor" => Self::Editor,
            "compiler" => Self::Compiler,
            "illustrator" => Self::Illustrator,
            "cover_artist" => Self::CoverArtist,
            "publisher" => Self::Publisher,
            _ => return None,
        })
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Writer => "writer",
            Self::Translator => "translator",
            Self::Editor => "editor",
            Self::Compiler => "compiler",
            Self::Illustrator => "illustrator",
            Self::CoverArtist => "cover_artist",
            Self::Publisher => "publisher",
        }
    }

    /// A published book needs one credit with a role that makes the work (INV-CAT-004).
    fn qualifies(self) -> bool {
        matches!(
            self,
            Self::Writer | Self::Translator | Self::Editor | Self::Compiler
        )
    }

    /// The agent kind a new name becomes; only a publisher is an organization.
    pub(crate) fn agent_kind(self) -> &'static str {
        match self {
            Self::Publisher => "organization",
            Self::Writer
            | Self::Translator
            | Self::Editor
            | Self::Compiler
            | Self::Illustrator
            | Self::CoverArtist => "person",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Language {
    Bengali,
    English,
}

impl Language {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Bengali => "bn",
            Self::English => "en",
        }
    }
}

/// One credit: the role, the name as stored and its exact key for agent matching.
#[derive(Debug, Clone)]
pub(crate) struct Credit {
    pub(crate) role: Role,
    pub(crate) name: DisplayText,
    pub(crate) key: ExactKey,
}

/// Where the book came from: the canonical URL and its key (`books/match` rule 1).
#[derive(Debug, Clone)]
pub(crate) struct SourceLink {
    pub(crate) url: String,
    pub(crate) key: BlobId,
}

fn source_link(
    url: Option<String>,
    key: Option<String>,
) -> Result<Option<SourceLink>, IntakeError> {
    match (url, key) {
        (None, None) => Ok(None),
        (Some(url), Some(key)) => {
            let fine = (1..=MAX_SOURCE_URL).contains(&url.chars().count())
                && (url.starts_with("https://") || url.starts_with("http://"))
                && !url.chars().any(char::is_control);
            let url = fine
                .then_some(url)
                .ok_or(IntakeError::Invalid("source_url"))?;
            Ok(Some(SourceLink {
                url,
                key: hash(&key, "source_key")?,
            }))
        }
        (Some(_), None) => Err(IntakeError::Invalid("source_key")),
        (None, Some(_)) => Err(IntakeError::Invalid("source_url")),
    }
}

/// A publish request that passed every metadata check.
#[derive(Debug, Clone)]
pub(crate) struct Intake {
    pub(crate) build_hash: BlobId,
    pub(crate) source_hash: BlobId,
    pub(crate) builder_version: String,
    pub(crate) ingestion_request_id: Option<String>,
    pub(crate) source: Option<SourceLink>,
    pub(crate) slug: SlugParam,
    pub(crate) title: DisplayText,
    /// The title's keys for duplicate matching (never empty).
    pub(crate) title_key: ExactKey,
    pub(crate) title_loose_key: FuzzyKey,
    pub(crate) subtitle: Option<DisplayText>,
    pub(crate) language: Language,
    pub(crate) edition_label: Option<DisplayText>,
    pub(crate) summary: Option<DisplayText>,
    pub(crate) preview_chars: i32,
    pub(crate) credits: Vec<Credit>,
    pub(crate) epub: BlobId,
    pub(crate) cover: Option<BlobId>,
    pub(crate) preview: BlobId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntakeError {
    /// The named field is missing, malformed or out of bounds.
    Invalid(&'static str),
    /// No writer, translator, editor or compiler credit.
    NoCredit,
}

impl Intake {
    /// The checked request, or the first field that fails.
    pub(crate) fn parse(body: PublishBody) -> Result<Self, IntakeError> {
        let (title, title_key) = title(&body.title)?;
        Ok(Self {
            credits: parse_credits(&body.credits)?,
            build_hash: hash(&body.build_hash, "build_hash")?,
            source_hash: hash(&body.source_hash, "source_hash")?,
            builder_version: plain(
                &body.builder_version,
                MAX_BUILDER_VERSION,
                "builder_version",
            )?,
            ingestion_request_id: request_id(body.ingestion_request_id)?,
            source: source_link(body.source_url, body.source_key)?,
            slug: SlugParam::parse(&body.slug).ok_or(IntakeError::Invalid("slug"))?,
            title_loose_key: FuzzyKey::new(title.as_str()),
            title,
            title_key,
            subtitle: optional(body.subtitle, MAX_SHORT_TEXT, "subtitle")?,
            language: language(&body.language)?,
            edition_label: optional(body.edition_label, MAX_SHORT_TEXT, "edition_label")?,
            summary: optional(body.summary, MAX_SUMMARY, "summary")?,
            preview_chars: i32::try_from(body.preview_chars)
                .map_err(|_| IntakeError::Invalid("preview_chars"))?,
            epub: hash(&body.epub_sha256, "epub_sha256")?,
            cover: body
                .cover_sha256
                .map(|text| hash(&text, "cover_sha256"))
                .transpose()?,
            preview: hash(&body.preview_sha256, "preview_sha256")?,
        })
    }
}

/// The title and its exact key; a title with no letters or digits has an empty key and cannot
/// be matched, so it is refused.
fn title(raw: &str) -> Result<(DisplayText, ExactKey), IntakeError> {
    let title = text(raw, MAX_TITLE).ok_or(IntakeError::Invalid("title"))?;
    let key = ExactKey::new(title.as_str());
    if key.as_str().is_empty() {
        return Err(IntakeError::Invalid("title"));
    }
    Ok((title, key))
}

fn hash(text: &str, field: &'static str) -> Result<BlobId, IntakeError> {
    BlobId::parse(text).ok_or(IntakeError::Invalid(field))
}

fn language(text: &str) -> Result<Language, IntakeError> {
    match text {
        "bn" => Ok(Language::Bengali),
        "en" => Ok(Language::English),
        _ => Err(IntakeError::Invalid("language")),
    }
}

fn request_id(raw: Option<String>) -> Result<Option<String>, IntakeError> {
    raw.map(|id| plain(&id, MAX_REQUEST_ID, "ingestion_request_id"))
        .transpose()
}

/// NFC text, trimmed, 1 to `max` characters, without control characters.
fn text(raw: &str, max: usize) -> Option<DisplayText> {
    let shown = DisplayText::new(raw.trim());
    let chars = shown.as_str().chars().count();
    let clean = !shown.as_str().chars().any(char::is_control);
    ((1..=max).contains(&chars) && clean).then_some(shown)
}

fn optional(
    raw: Option<String>,
    max: usize,
    field: &'static str,
) -> Result<Option<DisplayText>, IntakeError> {
    raw.map(|value| text(&value, max).ok_or(IntakeError::Invalid(field)))
        .transpose()
}

/// Printable ASCII without spaces, 1 to `max` bytes: version labels and request ids.
fn plain(raw: &str, max: usize, field: &'static str) -> Result<String, IntakeError> {
    let ok = (1..=max).contains(&raw.len()) && raw.bytes().all(|b| b.is_ascii_graphic());
    ok.then(|| raw.to_owned())
        .ok_or(IntakeError::Invalid(field))
}

pub(crate) fn parse_credits(raw: &[CreditBody]) -> Result<Vec<Credit>, IntakeError> {
    if raw.is_empty() || raw.len() > MAX_CREDITS {
        return Err(IntakeError::Invalid("credits"));
    }
    let credits = raw
        .iter()
        .map(parse_credit)
        .collect::<Option<Vec<_>>>()
        .filter(|credits| !has_repeats(credits))
        .ok_or(IntakeError::Invalid("credits"))?;
    if credits.iter().any(|credit| credit.role.qualifies()) {
        Ok(credits)
    } else {
        Err(IntakeError::NoCredit)
    }
}

/// A known role and a name whose exact key is not empty.
fn parse_credit(body: &CreditBody) -> Option<Credit> {
    let role = Role::parse(&body.role)?;
    let name = text(&body.name, MAX_NAME)?;
    let key = ExactKey::new(name.as_str());
    (!key.as_str().is_empty()).then_some(Credit { role, name, key })
}

/// The same name (by exact key) twice in one role.
fn has_repeats(credits: &[Credit]) -> bool {
    credits.iter().enumerate().any(|(index, credit)| {
        credits
            .iter()
            .take(index)
            .any(|earlier| earlier.role == credit.role && earlier.key == credit.key)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Intake, IntakeError, PublishBody};

    const H: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn body() -> Value {
        json!({
            "build_hash": H, "source_hash": H, "builder_version": "builder-1",
            "ingestion_request_id": "req-1", "slug": "pather-panchali",
            "title": "  পথের পাঁচালী ", "language": "bn", "preview_chars": 1200,
            "credits": [{"role": "writer", "name": "বিভূতিভূষণ বন্দ্যোপাধ্যায়"},
                        {"role": "publisher", "name": "Mitra & Ghosh"}],
            "epub_sha256": H, "preview_sha256": H
        })
    }

    fn parse(value: Value) -> Result<Intake, IntakeError> {
        let body: PublishBody =
            serde_json::from_value(value).map_err(|_| IntakeError::Invalid("body"))?;
        Intake::parse(body)
    }

    fn refused_for(value: &Value, field: &'static str) -> bool {
        parse(value.clone()).err() != Some(IntakeError::Invalid(field))
    }

    fn with(field: &str, value: Value) -> Value {
        let mut body = body();
        body.as_object_mut()
            .map(|map| map.insert(field.to_owned(), value));
        body
    }

    #[test]
    fn a_complete_request_parses_with_trimmed_text() {
        let intake = parse(body());
        assert!(intake.is_ok_and(|i| i.title.as_str() == "পথের পাঁচালী" && i.credits.len() == 2));
    }

    #[test]
    fn unknown_fields_and_bad_values_name_the_field() {
        let cases = [
            (with("extra", json!(1)), "body"),
            (with("build_hash", json!("ABC")), "build_hash"),
            (with("slug", json!("a b")), "slug"),
            (with("title", json!("   ")), "title"),
            (with("title", json!("x".repeat(501))), "title"),
            (with("title", json!("। - !")), "title"),
            (with("language", json!("fr")), "language"),
            (
                with("builder_version", json!("has space")),
                "builder_version",
            ),
            (with("credits", json!([])), "credits"),
            (
                with("credits", json!([{"role": "author", "name": "A"}])),
                "credits",
            ),
            (with("cover_sha256", json!("short")), "cover_sha256"),
        ];
        let failed: Vec<&str> = cases
            .into_iter()
            .filter(|(value, field)| refused_for(value, field))
            .map(|(_, field)| field)
            .collect();
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    fn the_same_name_twice_in_one_role_is_refused() {
        let credits =
            json!([{"role": "writer", "name": "A B"}, {"role": "writer", "name": "a  b"}]);
        assert_eq!(
            parse(with("credits", credits)).err(),
            Some(IntakeError::Invalid("credits"))
        );
    }

    #[test]
    fn a_book_without_a_qualifying_credit_is_no_credit() {
        let credits =
            json!([{"role": "illustrator", "name": "A"}, {"role": "publisher", "name": "P"}]);
        assert_eq!(
            parse(with("credits", credits)).err(),
            Some(IntakeError::NoCredit)
        );
    }
}
