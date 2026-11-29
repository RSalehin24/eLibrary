//! A cheap bound on how deeply a document nests, checked before parsing: the HTML tree builder
//! scans its stack of open elements for many start tags, so its time grows with the square of the
//! nesting depth (measured: 20,000 nested `<div>` take 9 s unoptimized, 40,000 take 38 s). A real
//! page nests a few dozen levels, so a document that opens thousands of elements without
//! closing them is refused instead of parsed.

/// Most open elements a document may leave unclosed at once (estimated from the raw text).
pub const MAX_OPEN_DEPTH: usize = 4_000;

/// Elements with no end tag, or whose end tag is optional, so an unclosed one does not stay open.
const SELF_CLOSING: [&str; 38] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr", "p", "li", "dt", "dd", "tr", "td", "th", "option", "optgroup", "tbody",
    "thead", "tfoot", "colgroup", "rb", "rt", "rp", "rtc", "head", "body", "html", "caption",
    "summary", "menuitem", "keygen",
];

/// Upper-bound estimate of the deepest nesting of `html`: start tags that stay open minus end
/// tags, at its peak. Comments and the contents of tags are read only as far as needed; the
/// estimate never needs to be exact, only to bound the parser's cost.
#[must_use]
pub fn open_depth(html: &str) -> usize {
    let mut depth = 0_usize;
    let mut peak = 0_usize;
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        rest = rest.get(at + 1..).unwrap_or_default();
        depth = step(rest, depth);
        peak = peak.max(depth);
    }
    peak
}

/// The depth after the tag that begins `after_lt` (the text following a `<`).
fn step(after_lt: &str, depth: usize) -> usize {
    if after_lt.starts_with('/') {
        return depth.saturating_sub(1);
    }
    let name: String = after_lt
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    let self_closed = after_lt
        .split('>')
        .next()
        .is_some_and(|tag| tag.ends_with('/'));
    let counts = !name.is_empty() && !self_closed && !SELF_CLOSING.contains(&name.as_str());
    depth + usize::from(counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_and_flat_documents_are_told_apart() {
        assert_eq!(open_depth("<div><div><p>x</p></div></div>"), 2);
        assert_eq!(open_depth(&"<p>x".repeat(10_000)), 0);
        assert_eq!(open_depth(&"<div>".repeat(5_000)), 5_000);
        assert_eq!(open_depth(&"<br>".repeat(5_000)), 0);
        assert_eq!(open_depth("<img src=a />"), 0);
    }

    #[test]
    fn end_tags_close_and_never_go_below_zero() {
        assert_eq!(open_depth("</div></div><b>x</b>"), 1);
    }
}
