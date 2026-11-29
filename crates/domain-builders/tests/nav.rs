//! Navigation documents: nav, NCX and the tree agree, text is escaped and the output is
//! well-formed (INV-ING-015, REQ-ING-025).

use std::collections::BTreeMap;

use contracts_ids::BookId;
use domain_builders::{NavMeta, nav_xhtml, ncx, page_href};
use domain_document::BlockId;
use domain_structure::{
    FrontLabels, Navigation, PageBody, TocEntry, TocRules, attach, build_type_a,
};
use domain_text::DisplayText;
use uuid::Uuid;

fn navigation(titles: &[(&str, u8)]) -> Navigation {
    let entries: Vec<TocEntry> = titles
        .iter()
        .enumerate()
        .map(|(n, (title, depth))| TocEntry {
            path: format!("/p/{n}"),
            title: DisplayText::new(title),
            depth: *depth,
        })
        .collect();
    let rules = TocRules {
        chapter_prefixes: vec!["/p/".to_owned()],
        cross_reference_prefixes: Vec::new(),
    };
    let mut tree = build_type_a(BookId::from_uuid(Uuid::from_u128(5)), &entries, &rules).tree;
    let pages: BTreeMap<String, PageBody> = (0..titles.len())
        .map(|n| {
            let path = format!("/p/{n}");
            let block = BlockId::derive("h", &path, 0);
            (path, PageBody::Blocks(vec![block]))
        })
        .collect();
    attach(&mut tree, pages);
    Navigation::from_tree(
        &tree,
        &FrontLabels {
            dedication: DisplayText::new("উৎসর্গ"),
            book_info: DisplayText::new("তথ্য"),
        },
    )
}

fn meta() -> NavMeta {
    NavMeta {
        identifier: "urn:uuid:00000000-0000-0000-0000-000000000005".to_owned(),
        title: DisplayText::new("বই <১> & \"আমি\""),
        language: "bn".to_owned(),
        contents_label: DisplayText::new("সূচিপত্র"),
    }
}

/// The next tag of `xml` as (is a closing tag, name), skipping declarations and empty elements,
/// with the text that follows it.
fn next_tag(xml: &str) -> Option<(Option<(bool, String)>, &str)> {
    let tail = xml.get(xml.find('<')? + 1..)?;
    let end = tail.find('>')?;
    let tag = tail.get(..end)?;
    let rest = tail.get(end + 1..)?;
    let skipped = tag.starts_with('?') || tag.starts_with('!') || tag.ends_with('/');
    let closing = tag.starts_with('/');
    let name = tag
        .trim_start_matches('/')
        .split_whitespace()
        .next()
        .unwrap_or_default();
    Some(((!skipped).then(|| (closing, name.to_owned())), rest))
}

/// Applies one tag to the stack of open elements; false when a closing tag does not match.
fn apply(stack: &mut Vec<String>, tag: Option<(bool, String)>) -> bool {
    match tag {
        None => true,
        Some((true, name)) => stack.pop().as_deref() == Some(name.as_str()),
        Some((false, name)) => {
            stack.push(name);
            true
        }
    }
}

/// Every start tag must be closed in order; void and self-closing elements are skipped.
fn balanced(xml: &str) -> bool {
    let mut stack: Vec<String> = Vec::new();
    let mut rest = xml;
    let mut ok = true;
    while let Some((tag, after)) = next_tag(rest) {
        rest = after;
        ok &= apply(&mut stack, tag);
    }
    ok && stack.is_empty()
}

fn hrefs(xml: &str, marker: &str) -> Vec<String> {
    xml.split(marker)
        .skip(1)
        .filter_map(|part| part.split('"').next().map(str::to_owned))
        .collect()
}

fn sample() -> Navigation {
    navigation(&[("এক", 0), ("এক-ক", 1), ("এক-খ", 1), ("দুই", 0)])
}

#[test]
fn nav_and_ncx_list_the_same_pages_in_the_same_order() {
    let nav = sample();
    let from_nav = hrefs(&nav_xhtml(&nav, &meta()), "<li><a href=\"");
    let from_ncx = hrefs(&ncx(&nav, &meta()), "<content src=\"");
    let expected: Vec<String> = nav.nav().iter().map(|i| page_href(i.target)).collect();
    assert_eq!(from_nav, expected);
    assert_eq!(from_ncx, expected);
}

#[test]
fn nesting_follows_the_tree_and_play_order_is_one_to_n() {
    let nav = sample();
    let doc = nav_xhtml(&nav, &meta());
    assert!(
        doc.contains("</a><ol><li>"),
        "children are nested under their parent"
    );
    assert_eq!(
        doc.matches("<ol>").count(),
        3,
        "root list, one child list, landmarks list"
    );
    let ncx = ncx(&nav, &meta());
    let orders: Vec<usize> = ncx
        .split("playOrder=\"")
        .skip(1)
        .filter_map(|p| p.split('"').next()?.parse().ok())
        .collect();
    assert_eq!(orders, [1, 2, 3, 4]);
    assert!(ncx.contains("<meta name=\"dtb:depth\" content=\"2\"/>"));
}

#[test]
fn text_is_escaped_and_documents_are_well_formed() {
    let nav = navigation(&[("<script>&", 0), ("\"ক\" 'খ'", 0)]);
    let doc = nav_xhtml(&nav, &meta());
    let ncx_doc = ncx(&nav, &meta());
    for xml in [&doc, &ncx_doc] {
        assert!(!xml.contains("<script>"));
        assert!(xml.contains("&lt;script&gt;&amp;"));
        assert!(balanced(xml), "{xml}");
    }
    assert!(doc.contains("<title>বই &lt;১&gt; &amp; &quot;আমি&quot;</title>"));
}

#[test]
fn the_documents_declare_language_and_namespaces_and_are_deterministic() {
    let nav = sample();
    let doc = nav_xhtml(&nav, &meta());
    assert!(doc.contains("xmlns:epub=\"http://www.idpf.org/2007/ops\""));
    assert!(doc.contains("lang=\"bn\" xml:lang=\"bn\""));
    assert!(doc.contains("epub:type=\"toc\"") && doc.contains("epub:type=\"landmarks\""));
    assert_eq!(doc, nav_xhtml(&sample(), &meta()));
    assert_eq!(ncx(&nav, &meta()), ncx(&sample(), &meta()));
}

#[test]
fn page_files_depend_only_on_the_section_id() {
    let nav = sample();
    let hrefs: Vec<String> = nav.nav().iter().map(|i| page_href(i.target)).collect();
    assert!(
        hrefs
            .iter()
            .all(|h| h.starts_with("text/") && h.rsplit('.').next() == Some("xhtml"))
    );
    assert!(hrefs.iter().all(|h| {
        h.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/.-".contains(c))
    }));
}
