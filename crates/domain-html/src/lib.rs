//! The allow-list HTML sanitizer shared by catalog, ingestion and reader (D-119). `SafeHtml` is
//! produced only by [`sanitize`] (planning/03-correctness/type-driven-design.md T-7): the output is
//! serialized by the sanitizer, never by joining input strings, and sanitizing twice changes
//! nothing. Each [`Profile`] pins its own allow-list in code, so every service applies the same one;
//! the reader's whole-book profile is [`sanitize_reading`], which also rewrites links.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;

use ammonia::{Builder, UrlRelative};

mod reading;
mod style;

pub use reading::{LinkMap, MAX_SECTION_BYTES, sanitize_reading};

/// Largest accepted preview input (limits table, provisional, assistant proposal). Ammonia does
/// not bound depth or node count, so the input size bounds the work instead.
pub const MAX_PREVIEW_BYTES: usize = 512 * 1024;
/// Largest inline markup of one block.
pub const MAX_INLINE_BYTES: usize = 256 * 1024;

/// Which allow-list applies. Only the book preview exists so far; the reader's whole-book profile
/// and ingestion's inline profile come with those services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Cover-less preview text (planning/05-services/ingestion/builder/README.md, Preview):
    /// headings, paragraphs, lists, quotes and inline emphasis; no links, images, URLs, ids or
    /// classes. The cover and metadata are served by their own routes.
    Preview,
    /// The inline markup of one block read from a source page (block-ir README): emphasis,
    /// line breaks, superscript, subscript, ruby and links that are `http`, `https` or an
    /// in-page `#anchor`; no ids, classes, styles or other URLs.
    Inline,
}

impl Profile {
    fn max_bytes(self) -> usize {
        match self {
            Self::Preview => MAX_PREVIEW_BYTES,
            Self::Inline => MAX_INLINE_BYTES,
        }
    }

    fn builder(self) -> &'static Builder<'static> {
        match self {
            Self::Preview => &PREVIEW,
            Self::Inline => &INLINE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SanitizeError {
    /// The input exceeds the profile's size limit.
    TooLarge,
}

impl fmt::Display for SanitizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("HTML input exceeds the size limit"),
        }
    }
}

impl std::error::Error for SanitizeError {}

/// HTML that passed an allow-list profile. There is no other constructor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeHtml(String);

impl SafeHtml {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

/// Parses `input` as an HTML fragment and keeps only what `profile` allows: listed elements keep
/// their listed attributes, `script`, `style` and embedding elements are removed with their
/// content, other elements are unwrapped keeping their text, and comments are dropped.
///
/// # Errors
/// [`SanitizeError::TooLarge`] when `input` is longer than the profile allows.
pub fn sanitize(profile: Profile, input: &str) -> Result<SafeHtml, SanitizeError> {
    if input.len() > profile.max_bytes() {
        return Err(SanitizeError::TooLarge);
    }
    Ok(SafeHtml(profile.builder().clean(input).to_string()))
}

const PREVIEW_TAGS: [&str; 24] = [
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
    "blockquote",
    "strong",
    "em",
    "b",
    "i",
    "sup",
    "sub",
    "ruby",
    "rt",
    "rp",
];

/// Removed together with their content (reading-copy.md, Sanitizer: "removed outright").
const REMOVED_WITH_CONTENT: [&str; 16] = [
    "script", "style", "template", "iframe", "object", "embed", "form", "noscript", "svg", "math",
    "audio", "video", "select", "textarea", "noembed", "noframes",
];

static PREVIEW: LazyLock<Builder<'static>> = LazyLock::new(|| {
    let mut builder = Builder::empty();
    builder
        .tags(PREVIEW_TAGS.into_iter().collect())
        .clean_content_tags(REMOVED_WITH_CONTENT.into_iter().collect())
        .generic_attributes(["lang", "dir"].into_iter().collect())
        .generic_attribute_prefixes(HashSet::new())
        .tag_attributes(HashMap::new())
        .tag_attribute_values(HashMap::new())
        .set_tag_attribute_values(HashMap::new())
        .allowed_classes(HashMap::new())
        .url_schemes(HashSet::new())
        .url_relative(UrlRelative::Deny)
        .link_rel(None)
        .id_prefix(None)
        .strip_comments(true);
    builder
});

const INLINE_TAGS: [&str; 11] = [
    "strong", "em", "b", "i", "a", "br", "sup", "sub", "ruby", "rt", "rp",
];

/// A relative reference is kept only when it is an in-page anchor.
fn anchor_only(url: &str) -> Option<std::borrow::Cow<'_, str>> {
    url.starts_with('#')
        .then_some(std::borrow::Cow::Borrowed(url))
}

static INLINE: LazyLock<Builder<'static>> = LazyLock::new(|| {
    let mut builder = Builder::empty();
    builder
        .tags(INLINE_TAGS.into_iter().collect())
        .clean_content_tags(REMOVED_WITH_CONTENT.into_iter().collect())
        .generic_attributes(["lang", "dir"].into_iter().collect())
        .generic_attribute_prefixes(HashSet::new())
        .tag_attributes(HashMap::from([("a", HashSet::from(["href"]))]))
        .tag_attribute_values(HashMap::new())
        .set_tag_attribute_values(HashMap::new())
        .allowed_classes(HashMap::new())
        .url_schemes(HashSet::from(["http", "https"]))
        .url_relative(UrlRelative::Custom(Box::new(anchor_only)))
        .link_rel(Some("noopener noreferrer nofollow"))
        .id_prefix(None)
        .strip_comments(true);
    builder
});

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn preview(input: &str) -> String {
        sanitize(Profile::Preview, input).map_or_else(|e| e.to_string(), SafeHtml::into_string)
    }

    #[test]
    fn keeps_bengali_text_and_structure() {
        let input = "<h2 lang=\"bn\">প্রথম অধ্যায়</h2><p>আমি <strong>বাংলায়</strong> গান গাই।</p>";
        assert_eq!(preview(input), input);
    }

    #[test]
    fn removes_scripts_handlers_and_urls() {
        let input = "<p onclick=\"x()\" style=\"color:red\" id=\"a\" class=\"c\">t</p>\
            <script>alert(1)</script><a href=\"javascript:alert(1)\">link</a>\
            <img src=\"https://evil.example/x.png\" onerror=\"x()\"><!-- note -->";
        assert_eq!(preview(input), "<p>t</p>link");
    }

    #[test]
    fn removes_embedding_elements_with_their_content() {
        let input = "<svg><script>alert(1)</script><text>s</text></svg>\
            <iframe src=\"https://e.example\">f</iframe><style>p{}</style>\
            <form><textarea>t</textarea></form><math><mi>x</mi></math>ok";
        assert_eq!(preview(input), "ok");
    }

    #[test]
    fn unwraps_unknown_elements_keeping_text() {
        assert_eq!(
            preview("<section><nav><a href=\"#c1\">এক</a></nav></section>"),
            "এক"
        );
    }

    #[test]
    fn escapes_text_that_looks_like_markup() {
        assert_eq!(preview("<p>&lt;script&gt;</p>"), "<p>&lt;script&gt;</p>");
    }

    fn inline(input: &str) -> String {
        sanitize(Profile::Inline, input).map_or_else(|e| e.to_string(), SafeHtml::into_string)
    }

    #[test]
    fn inline_keeps_emphasis_breaks_and_safe_links_only() {
        assert_eq!(inline("<strong>ক</strong><br>খ"), "<strong>ক</strong><br>খ");
        assert_eq!(
            inline("<a href=\"https://e.example/x\" onclick=\"x()\">l</a>"),
            "<a href=\"https://e.example/x\" rel=\"noopener noreferrer nofollow\">l</a>"
        );
        assert_eq!(
            inline("<a href=\"#note1\">১</a>"),
            "<a href=\"#note1\" rel=\"noopener noreferrer nofollow\">১</a>"
        );
        assert_eq!(
            inline("<a href=\"javascript:alert(1)\">l</a>"),
            "<a rel=\"noopener noreferrer nofollow\">l</a>"
        );
        assert_eq!(
            inline("<a href=\"other.html\">l</a>"),
            "<a rel=\"noopener noreferrer nofollow\">l</a>"
        );
        assert_eq!(
            inline("<p class=\"c\">t</p><img src=\"x\"><script>1</script>"),
            "t"
        );
    }

    #[test]
    fn size_limit_is_inclusive() {
        let at_limit = "a".repeat(MAX_PREVIEW_BYTES);
        assert!(sanitize(Profile::Preview, &at_limit).is_ok());
        let over = "a".repeat(MAX_PREVIEW_BYTES + 1);
        assert_eq!(
            sanitize(Profile::Preview, &over),
            Err(SanitizeError::TooLarge)
        );
    }

    #[test]
    fn deep_nesting_within_the_limit_does_not_overflow() {
        let depth = MAX_PREVIEW_BYTES / 11;
        let input = format!("{}x{}", "<div>".repeat(depth), "</div>".repeat(depth));
        assert!(input.len() <= MAX_PREVIEW_BYTES);
        assert!(sanitize(Profile::Preview, &input).is_ok());
    }

    fn html_like() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            Just("<p>".to_owned()),
            Just("</p>".to_owned()),
            Just("<script>".to_owned()),
            Just("<a href=\"javascript:x\">".to_owned()),
            Just("<img src=x onerror=y>".to_owned()),
            Just("<svg><p>".to_owned()),
            Just("<!--".to_owned()),
            Just("-->".to_owned()),
            Just("<strong lang=bn>".to_owned()),
            Just("&amp;".to_owned()),
            Just("<".to_owned()),
            Just(">".to_owned()),
            Just("\"".to_owned()),
            "[a-zঅ-হ ।]{0,8}",
        ];
        proptest::collection::vec(piece, 0..40).prop_map(|parts| parts.concat())
    }

    proptest! {
        #[test]
        fn sanitizing_twice_changes_nothing(input in html_like()) {
            let once = preview(&input);
            prop_assert_eq!(preview(&once), once);
        }

        #[test]
        fn output_has_no_script_handler_or_url(input in html_like()) {
            let out = preview(&input).to_lowercase();
            prop_assert!(!out.contains("<script"));
            prop_assert!(!out.contains("<svg"));
            prop_assert!(!out.contains("<img"));
            prop_assert!(!out.contains("onerror"));
            prop_assert!(!out.contains("href"));
            prop_assert!(!out.contains("javascript:"));
        }
    }
}
