//! The text layer of a sanitized section (D-127), the string that anchors and in-book search
//! point into. Rules, which the browser renderer repeats exactly (TST-RDR-025):
//!
//! 1. Walk the section in document order and append every text node as it stands (entities
//!    decoded, whitespace untouched).
//! 2. A `<br>` appends one newline.
//! 3. The start and the end of a block element append one newline, unless the layer is still
//!    empty or already ends with a newline.
//! 4. The whole result is normalized to NFC, once, after the walk (a combining mark in the next
//!    element joins the letter before it).
//! 5. Offsets count UTF-16 code units of that result.
//!
//! The input is the sanitizer's own serialization, so tags are well formed and attribute values
//! are quoted; the walk needs no HTML parser.

use unicode_normalization::UnicodeNormalization;

/// Elements whose start and end are block boundaries.
const BLOCKS: [&str; 41] = [
    "p",
    "div",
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
    "pre",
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
    "hr",
    "section",
    "article",
    "aside",
    "main",
    "colgroup",
    "col",
    "address",
    "details",
    "summary",
    "header",
    "footer",
    "nav",
    "fieldset",
    "legend",
];

/// The text layer of `html`.
#[must_use]
pub fn text_layer(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some((text, tail)) = split_at_tag(rest) {
        out.push_str(&decode(text));
        rest = tag(&mut out, tail);
    }
    out.push_str(&decode(rest));
    out.nfc().collect()
}

/// The text before the next `<` and the text from it on; `None` when there is no tag left.
fn split_at_tag(text: &str) -> Option<(&str, &str)> {
    text.find('<').and_then(|at| text.split_at_checked(at))
}

/// Number of UTF-16 code units in `text`: the unit of every anchor offset.
#[must_use]
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Handles the tag at the start of `tail` and returns what follows it.
fn tag<'a>(out: &mut String, tail: &'a str) -> &'a str {
    if let Some(comment) = tail.strip_prefix("<!--") {
        return comment.split_once("-->").map_or("", |(_, after)| after);
    }
    let Some(end) = tag_end(tail) else {
        out.push_str(&decode(tail));
        return "";
    };
    let (inner, after) = (tail.get(1..end), tail.get(end + 1..));
    if let Some(inner) = inner {
        element(out, inner);
    }
    after.unwrap_or("")
}

/// Index of the `>` that closes the tag, skipping quoted attribute values.
fn tag_end(tail: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    tail.char_indices().find_map(|(index, found)| {
        let closes = found == '>' && quote.is_none();
        quote = next_quote(quote, found);
        closes.then_some(index)
    })
}

fn next_quote(open: Option<char>, found: char) -> Option<char> {
    match open {
        Some(current) if current == found => None,
        Some(_) => open,
        None => matches!(found, '"' | '\'').then_some(found),
    }
}

/// Applies rules 2 and 3 to the inside of one tag (`p class="x"`, `/p`, `br`).
fn element(out: &mut String, inner: &str) {
    let closing = inner.starts_with('/');
    let name: String = inner
        .trim_start_matches('/')
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .map(|letter| letter.to_ascii_lowercase())
        .collect();
    if name == "br" && !closing {
        out.push('\n');
    } else if BLOCKS.contains(&name.as_str()) {
        boundary(out);
    }
}

fn boundary(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

/// Resolves character references: the six the serializer writes, and numeric ones.
fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, from)) = rest.split_once('&') {
        out.push_str(before);
        let (decoded, after) = reference(from).unwrap_or(('&', from));
        out.push(decoded);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The character named at the start of `from` (just after an `&`) and the text after the `;`.
fn reference(from: &str) -> Option<(char, &str)> {
    let (name, after) = from.split_once(';')?;
    let decoded = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ => numeric(name.strip_prefix('#')?)?,
    };
    (name.len() <= 10).then_some((decoded, after))
}

fn numeric(digits: &str) -> Option<char> {
    let code = match digits.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => digits.parse().ok()?,
    };
    char::from_u32(code).filter(|found| *found != '\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_nodes_in_order_with_boundaries_and_breaks() {
        assert_eq!(text_layer("<p>a<b>b</b></p><p>c<br>d</p>"), "ab\nc\nd\n");
        assert_eq!(text_layer("x<p>y</p>z"), "x\ny\nz");
        assert_eq!(text_layer("<div><p>a</p></div>"), "a\n");
        assert_eq!(text_layer(""), "");
    }

    #[test]
    fn a_break_always_counts_and_a_boundary_never_doubles() {
        assert_eq!(text_layer("<p>a<br></p><p>b</p>"), "a\nb\n");
        assert_eq!(text_layer("<p>a<br><br></p>"), "a\n\n");
        assert_eq!(text_layer("<hr><p>a</p>"), "a\n");
    }

    #[test]
    fn entities_and_quoted_angle_brackets() {
        assert_eq!(
            text_layer("<p title=\"a>b\">&lt;&amp;&gt;&quot;&#65;&#x42;&nbsp;&bogus; &</p>"),
            "<&>\"AB\u{a0}&bogus; &\n"
        );
    }

    #[test]
    fn the_whole_layer_is_normalized_not_each_node() {
        let layer = text_layer("<span>\u{995}\u{9c7}</span><span>\u{9be}</span>");
        assert_eq!(layer, "\u{995}\u{9cb}");
        assert_eq!(utf16_len(&layer), 2);
    }

    #[test]
    fn offsets_count_utf16_units() {
        assert_eq!(utf16_len("a\u{1F468}\u{200D}\u{1F469}"), 6);
        assert_eq!(utf16_len("\u{985}\u{9be}"), 2);
    }

    #[test]
    fn comments_and_unterminated_tags_do_not_break_the_walk() {
        assert_eq!(text_layer("a<!-- <p> -->b"), "ab");
        assert_eq!(text_layer("a<!-- never closed"), "a");
        assert_eq!(text_layer("a<p"), "a<p");
    }
}
