//! What a block holds: its plain text, its sanitized inline markup and the facts the classifier
//! uses (block-ir README, "Parsing rules" 4 to 9). Iterative, so nesting cannot overflow the stack.

use std::rc::Rc;

use domain_document::{Mark, Marks};
use domain_html::{Profile, SafeHtml, sanitize};

use crate::Node;

const KEPT: [&str; 11] = [
    "strong", "em", "b", "i", "a", "br", "sup", "sub", "ruby", "rt", "rp",
];
const NOT_CONTENT: [&str; 6] = ["script", "style", "template", "noscript", "head", "title"];

/// The text and markup of the children of one block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inline {
    /// Whitespace collapsed to single spaces.
    pub text: String,
    pub marks: Marks,
    pub html: SafeHtml,
}

/// The block's inline content cannot be kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLarge;

enum Step {
    Visit(Rc<Node>, bool),
    Close(&'static str),
}

#[derive(Default)]
struct Reader {
    stack: Vec<Step>,
    raw_text: String,
    outside_strong: bool,
    marks: Marks,
    markup: String,
}

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
}

fn kept_name(name: &str) -> Option<&'static str> {
    KEPT.iter().find(|kept| **kept == name).copied()
}

fn href_attr(href: Option<String>) -> String {
    href.map_or_else(String::new, |h| {
        let mut quoted = String::from(" href=\"");
        escape(&h, &mut quoted);
        quoted.push('"');
        quoted
    })
}

fn open_tag(reader: &mut Reader, node: &Node, name: &'static str) {
    let href = node.attr("href").filter(|_| name == "a");
    reader.marks = reader.marks.with_if(Mark::HasLink, href.is_some());
    reader.markup.push('<');
    reader.markup.push_str(name);
    reader.markup.push_str(&href_attr(href));
    reader.markup.push('>');
}

fn visit_text(reader: &mut Reader, text: &str, in_strong: bool) {
    reader.raw_text.push_str(text);
    reader.outside_strong |= !in_strong && text.chars().any(|c| !c.is_whitespace());
    escape(text, &mut reader.markup);
}

fn line_break(reader: &mut Reader) {
    reader.marks = reader.marks.with(Mark::HasBreak);
    reader.raw_text.push(' ');
    reader.markup.push_str("<br>");
}

fn visit_element(reader: &mut Reader, node: &Rc<Node>, (name, in_strong): (&str, bool)) {
    let strong = in_strong || name == "strong" || name == "b";
    let tag = kept_name(name).filter(|tag| *tag != "br");
    if let Some(tag) = tag {
        open_tag(reader, node, tag);
        reader.stack.push(Step::Close(tag));
    }
    reader.stack.extend(
        node.children()
            .into_iter()
            .rev()
            .map(|c| Step::Visit(c, strong)),
    );
}

fn visit_node(reader: &mut Reader, node: &Rc<Node>, in_strong: bool) {
    match (node.text(), node.html_name()) {
        (Some(text), _) => visit_text(reader, &text, in_strong),
        (None, Some(name)) if name == "br" => line_break(reader),
        (None, Some(name)) if !NOT_CONTENT.contains(&name.as_str()) => {
            visit_element(reader, node, (&name, in_strong));
        }
        (None, _) => {}
    }
}

fn run_step(reader: &mut Reader, step: Step) {
    match step {
        Step::Close(tag) => {
            reader.markup.push_str("</");
            reader.markup.push_str(tag);
            reader.markup.push('>');
        }
        Step::Visit(node, in_strong) => visit_node(reader, &node, in_strong),
    }
}

fn finish(reader: &Reader) -> Result<Inline, TooLarge> {
    let text = reader
        .raw_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    let facts = [
        (Mark::StrongOnly, !text.is_empty() && !reader.outside_strong),
        (
            Mark::AllCaps,
            !letters.is_empty() && letters.iter().all(|c| c.is_uppercase()),
        ),
        (Mark::EndsWithDanda, text.ends_with('।')),
        (Mark::HasNbsp, reader.raw_text.contains('\u{a0}')),
    ];
    let marks = facts
        .into_iter()
        .fold(reader.marks, |marks, (mark, on)| marks.with_if(mark, on));
    let html = sanitize(Profile::Inline, &reader.markup).map_err(|_| TooLarge)?;
    Ok(Inline { text, marks, html })
}

/// Reads the inline content of `children`, a block's child nodes in document order.
///
/// # Errors
/// [`TooLarge`] when the markup exceeds the inline profile's limit.
pub fn read_inline(children: &[Rc<Node>]) -> Result<Inline, TooLarge> {
    let mut reader = Reader {
        stack: children
            .iter()
            .rev()
            .map(|c| Step::Visit(Rc::clone(c), false))
            .collect(),
        ..Reader::default()
    };
    while let Some(step) = reader.stack.pop() {
        run_step(&mut reader, step);
    }
    finish(&reader)
}
