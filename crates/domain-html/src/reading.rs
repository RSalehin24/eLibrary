//! The reading profile: the whole-book allow-list for reading copies (reading-copy.md,
//! Sanitizer; D-126). Links are rewritten by a [`LinkMap`] the caller supplies, so this crate
//! knows nothing about EPUB paths.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use ammonia::{Builder, UrlRelative};

use crate::{REMOVED_WITH_CONTENT, SafeHtml, SanitizeError, style};

/// Largest accepted section (limits table: provisional, assistant proposal). Ammonia does not
/// bound depth or node count, so the input size bounds the work instead.
pub const MAX_SECTION_BYTES: usize = 8 * 1024 * 1024;

const TAGS: [&str; 56] = [
    "p",
    "div",
    "span",
    "br",
    "hr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "dl",
    "dt",
    "dd",
    "blockquote",
    "strong",
    "em",
    "b",
    "i",
    "u",
    "s",
    "small",
    "sub",
    "sup",
    "cite",
    "code",
    "pre",
    "abbr",
    "q",
    "mark",
    "ruby",
    "rt",
    "rp",
    "bdi",
    "bdo",
    "figure",
    "figcaption",
    "table",
    "caption",
    "thead",
    "tbody",
    "tfoot",
    "tr",
    "td",
    "th",
    "colgroup",
    "col",
    "img",
    "a",
    "section",
    "article",
    "aside",
    "main",
];

const LONGEST_TOKEN: usize = 64;
const LONGEST_ID: usize = 128;
const LONGEST_SPAN: usize = 4;

/// What a reference in a section turns into. Called with the raw `href` or `src` value of every
/// relative reference (`chapter2.xhtml#a`, `#a`, `images/x.png`); absolute URLs never reach it.
/// `None` removes the attribute. Its answers must map to themselves when asked again, or the
/// profile is not idempotent.
pub trait LinkMap: Send + Sync {
    fn rewrite(&self, reference: &str) -> Option<String>;
}

/// Parses `input` as an HTML fragment and keeps only what the reading profile allows.
///
/// # Errors
/// [`SanitizeError::TooLarge`] when `input` is longer than [`MAX_SECTION_BYTES`].
pub fn sanitize_reading(input: &str, links: &dyn LinkMap) -> Result<SafeHtml, SanitizeError> {
    if input.len() > MAX_SECTION_BYTES {
        return Err(SanitizeError::TooLarge);
    }
    let evaluator = move |reference: &str| links.rewrite(reference).map(Cow::<str>::Owned);
    let mut builder = Builder::empty();
    builder
        .tags(TAGS.into_iter().collect())
        .clean_content_tags(REMOVED_WITH_CONTENT.into_iter().collect())
        .generic_attributes(
            ["lang", "dir", "id", "class", "style"]
                .into_iter()
                .collect(),
        )
        .generic_attribute_prefixes(HashSet::new())
        .tag_attributes(attributes())
        .tag_attribute_values(HashMap::new())
        .set_tag_attribute_values(HashMap::new())
        .allowed_classes(HashMap::new())
        .url_schemes(HashSet::new())
        .url_relative(UrlRelative::Custom(Box::new(Evaluator(evaluator))))
        .attribute_filter(filter)
        .link_rel(None)
        .id_prefix(None)
        .strip_comments(true);
    Ok(SafeHtml(builder.clean(input).to_string()))
}

struct Evaluator<F>(F);

impl<'a, F> ammonia::UrlRelativeEvaluate<'a> for Evaluator<F>
where
    F: Fn(&str) -> Option<Cow<'static, str>> + Send + Sync + 'a,
{
    fn evaluate<'url>(&self, reference: &'url str) -> Option<Cow<'url, str>> {
        (self.0)(reference)
    }
}

fn attributes() -> HashMap<&'static str, HashSet<&'static str>> {
    HashMap::from([
        ("a", HashSet::from(["href"])),
        ("img", HashSet::from(["src", "alt"])),
        ("td", HashSet::from(["colspan", "rowspan"])),
        ("th", HashSet::from(["colspan", "rowspan"])),
        ("col", HashSet::from(["span"])),
        ("colgroup", HashSet::from(["span"])),
    ])
}

/// Narrows the values of the attributes the allow-list lets through.
fn filter<'u>(_element: &str, attribute: &str, value: &'u str) -> Option<Cow<'u, str>> {
    match attribute {
        "style" => style::clean(value).map(Cow::Owned),
        "id" => safe_name(value, LONGEST_ID).then_some(Cow::Borrowed(value)),
        "class" => classes(value).map(Cow::Owned),
        "dir" => matches!(value, "ltr" | "rtl" | "auto").then_some(Cow::Borrowed(value)),
        "lang" => language(value).then_some(Cow::Borrowed(value)),
        "colspan" | "rowspan" | "span" => span(value).then_some(Cow::Borrowed(value)),
        _ => Some(Cow::Borrowed(value)),
    }
}

/// Letters, digits, `_`, `-`, `.` and `:`, starting with a letter.
fn safe_name(value: &str, longest: usize) -> bool {
    value.len() <= longest
        && value.starts_with(|first: char| first.is_ascii_alphabetic())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.:".contains(&byte))
}

fn classes(value: &str) -> Option<String> {
    let kept: Vec<&str> = value
        .split_ascii_whitespace()
        .filter(|token| safe_name(token, LONGEST_TOKEN) && !token.contains(':'))
        .collect();
    (!kept.is_empty()).then(|| kept.join(" "))
}

/// A BCP 47 tag shape: letters, digits and `-`, at most 35 characters.
fn language(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 35
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn span(value: &str) -> bool {
    (1..=LONGEST_SPAN).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}
