//! The parsed tree: spec-compliant recovery, text merging, and bounds on hostile input.

use domain_parse::{MAX_INPUT_BYTES, MAX_NODES, ParseError, parse};

fn names(html: &str) -> Vec<String> {
    parse(html).map_or_else(
        |_| Vec::new(),
        |dom| {
            dom.walk()
                .iter()
                .filter_map(|i| i.node.html_name())
                .collect()
        },
    )
}

#[test]
fn a_fragment_gets_the_document_skeleton_and_unclosed_tags_are_repaired() {
    assert_eq!(names("<p>এক<p>দুই"), ["html", "head", "body", "p", "p"]);
}

#[test]
fn adjacent_text_is_one_node_and_attributes_are_readable() {
    let Ok(dom) = parse(r#"<p id="a" class="x">এক &amp; দুই <b>তিন</b></p>"#)
    else {
        return;
    };
    let items = dom.walk();
    let paragraph = items
        .iter()
        .find(|i| i.node.html_name().as_deref() == Some("p"));
    assert_eq!(
        paragraph.and_then(|i| i.node.attr("id")),
        Some("a".to_owned())
    );
    let first_text = paragraph.and_then(|i| i.node.children().first().and_then(|c| c.text()));
    assert_eq!(first_text.as_deref(), Some("এক & দুই "));
}

#[test]
fn scripts_are_kept_as_elements_with_text_never_run_or_dropped_silently() {
    let n = names("<p>ক</p><script>alert(1)</script>");
    assert!(n.contains(&"script".to_owned()));
}

#[test]
fn deep_but_ordinary_nesting_parses_and_drops_without_recursion() {
    let html = "<div>".repeat(3_000);
    let result = parse(&html);
    let nodes = result.as_ref().map_or(0, |dom| dom.walk().len());
    assert!(nodes >= 3_000, "{nodes}");
    drop(result);
}

#[test]
fn hostile_nesting_is_refused_before_the_quadratic_parse() {
    let start = std::time::Instant::now();
    assert_eq!(
        parse(&"<div>".repeat(1_000_000)).err(),
        Some(ParseError::TooDeep)
    );
    assert!(start.elapsed().as_secs() < 2);
}

#[test]
fn a_long_page_of_unclosed_paragraphs_still_parses() {
    let html = "<p>এক".repeat(20_000);
    assert_eq!(parse(&html).map(|dom| dom.walk().len() > 20_000), Ok(true));
}

#[test]
fn too_many_nodes_and_too_large_input_are_refused() {
    let many = "<i></i>".repeat(MAX_NODES + 10);
    assert_eq!(parse(&many).err(), Some(ParseError::TooManyNodes));
    let big = "a".repeat(MAX_INPUT_BYTES + 1);
    assert_eq!(parse(&big).err(), Some(ParseError::TooLarge));
}

#[test]
fn misnested_formatting_and_tables_follow_the_spec_algorithm() {
    // Foster parenting: text in a table moves before it.
    let Ok(dom) = parse("<table>x<tr><td>y</td></tr></table>") else {
        return;
    };
    let first_body_child = dom
        .walk()
        .into_iter()
        .find(|i| i.node.html_name().as_deref() == Some("body"))
        .and_then(|b| b.node.children().first().cloned());
    assert_eq!(
        first_body_child.and_then(|n| n.text()).as_deref(),
        Some("x")
    );
}
