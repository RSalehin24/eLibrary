//! Turns an XHTML spine document into the HTML fragment the sanitizer reads: the inside of
//! `<body>`, with self-closing elements written out. An HTML parser treats `<a id="x"/>` as an
//! open tag and would swallow the text after it into the anchor, so empty non-void elements get
//! their closing tag first.

use crate::markup::{split_at_tag, tag_end};

/// Elements that never have content in HTML.
const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// The sanitizer input for one XHTML document.
#[must_use]
pub(crate) fn body_fragment(document: &str) -> String {
    let text = document.strip_prefix('\u{feff}').unwrap_or(document);
    expand_empty(inside_body(text).unwrap_or(text))
}

/// The text between `<body ...>` and the last `</body`, when the document has a body.
fn inside_body(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    let open = lower
        .match_indices("<body")
        .map(|(at, _)| at)
        .find(|at| lower.get(at + 5..).is_some_and(starts_a_tag_end))?;
    let tail = text.get(open..)?;
    let start = open + tag_end(tail)? + 1;
    let stop = lower
        .rfind("</body")
        .filter(|close| *close >= start)
        .unwrap_or(text.len());
    text.get(start..stop)
}

/// True when the text after `<body` continues the tag name no further.
fn starts_a_tag_end(after: &str) -> bool {
    after.starts_with([' ', '\t', '\r', '\n', '>', '/'])
}

fn expand_empty(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len() + 64);
    let mut rest = fragment;
    while let Some((text, tail)) = split_at_tag(rest) {
        out.push_str(text);
        rest = copy_tag(&mut out, tail);
    }
    out.push_str(rest);
    out
}

/// Copies the tag at the start of `tail` into `out`, expanding a self-closing one; returns what
/// follows it.
fn copy_tag<'a>(out: &mut String, tail: &'a str) -> &'a str {
    if tail.starts_with("<!--") {
        return copy_through(out, tail, "-->");
    }
    if tail.starts_with("<!") || tail.starts_with("<?") {
        return copy_through(out, tail, ">");
    }
    let Some(end) = tag_end(tail) else {
        out.push_str(tail);
        return "";
    };
    let tag = tail.get(..=end).unwrap_or(tail);
    out.push_str(&expanded(tag));
    tail.get(end + 1..).unwrap_or("")
}

/// The tag as written, or, for a self-closing non-void start tag, with its closing tag added.
fn expanded(tag: &str) -> String {
    match self_closing_name(tag) {
        Some(name) => format!("{}></{name}>", tag.trim_end_matches("/>").trim_end()),
        None => tag.to_owned(),
    }
}

/// Copies `tail` up to and including `terminator`, or all of it.
fn copy_through<'a>(out: &mut String, tail: &'a str, terminator: &str) -> &'a str {
    let split = tail
        .find(terminator)
        .and_then(|at| tail.split_at_checked(at + terminator.len()));
    let (copied, after) = split.unwrap_or((tail, ""));
    out.push_str(copied);
    after
}

/// The lowercase name of a self-closing start tag of an element that is not void.
fn self_closing_name(tag: &str) -> Option<String> {
    let inner = tag.strip_prefix('<')?.strip_suffix("/>")?;
    let name: String = inner
        .chars()
        .take_while(|found| found.is_ascii_alphanumeric() || matches!(found, ':' | '-'))
        .map(|found| found.to_ascii_lowercase())
        .collect();
    (!name.is_empty() && !VOID.contains(&name.as_str())).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_inside_of_the_body_and_nothing_of_the_head() {
        let document = "\u{feff}<?xml version=\"1.0\"?><html><head><title>T</title></head>\
            <BODY class=\"a>b\"><p>x</p></BODY></html>";
        assert_eq!(body_fragment(document), "<p>x</p>");
        assert_eq!(body_fragment("<p>no body</p>"), "<p>no body</p>");
        assert_eq!(
            body_fragment("<bodyguard>x</bodyguard>"),
            "<bodyguard>x</bodyguard>"
        );
    }

    #[test]
    fn expands_self_closing_elements_but_not_void_ones() {
        assert_eq!(
            body_fragment("<body><a id=\"p1\"/>text<br/><img src=\"a.png\" /><span/></body>"),
            "<a id=\"p1\"></a>text<br/><img src=\"a.png\" /><span></span>"
        );
    }

    #[test]
    fn leaves_comments_and_declarations_alone() {
        assert_eq!(
            body_fragment("<body><!-- <a/> --><![CDATA[<b/>]]><p/></body>"),
            "<!-- <a/> --><![CDATA[<b/>]]><p></p>"
        );
    }
}
