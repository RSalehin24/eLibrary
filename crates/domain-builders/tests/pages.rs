//! The XHTML pages: escaping, XHTML-safe block markup, the title shown once, stable section ids.

use contracts_ids::SectionId;
use domain_builders::{PageStyle, book_info_page, chapter_page, contents_page, title_page};
use domain_document::{Block, BlockKind, HeadingLevel, Origin, PageRef};
use domain_html::{Profile, sanitize};
use domain_text::DisplayText;
use uuid::Uuid;

fn style() -> PageStyle {
    PageStyle {
        language: "bn".to_owned(),
        stylesheet: "../style.css".to_owned(),
    }
}

fn block(n: u32, kind: BlockKind, (markup, text): (&str, &str)) -> Block {
    let origin = Origin {
        page: PageRef {
            url_key: "/b".to_owned(),
            sha256: "ab".to_owned(),
        },
        dom_path: format!("p[{n}]"),
        ordinal: n,
    };
    let html = sanitize(Profile::Inline, markup).unwrap_or_else(|_| unreachable!());
    Block::new(origin, kind, (DisplayText::new(text), html))
}

fn section() -> SectionId {
    SectionId::from_uuid(Uuid::from_u128(9))
}

#[test]
fn the_title_page_escapes_title_and_author() {
    let page = title_page(
        &style(),
        &DisplayText::new("বই <১> & \"আমি\""),
        Some(&DisplayText::new("লেখক & সহযোগী")),
    );
    assert!(page.contains("<h1 class=\"title\">বই &lt;১&gt; &amp; &quot;আমি&quot;</h1>"));
    assert!(page.contains("<p class=\"author\">লেখক &amp; সহযোগী</p>"));
    assert!(page.contains("href=\"../style.css\""));
    assert!(page.contains("lang=\"bn\" xml:lang=\"bn\""));
    assert!(!title_page(&style(), &DisplayText::new("ক"), None).contains("class=\"author\""));
}

#[test]
fn the_book_info_page_lists_key_value_lines_in_order() {
    let lines = [
        (DisplayText::new("লেখক"), DisplayText::new("এক")),
        (DisplayText::new("প্রকাশক"), DisplayText::new("<দুই>")),
    ];
    let page = book_info_page(&style(), &DisplayText::new("বই বিষয়ক তথ্য"), &lines);
    let first = page.find("লেখক");
    let second = page.find("প্রকাশক");
    assert!(first < second && first.is_some());
    assert!(page.contains("&lt;দুই&gt;"));
}

#[test]
fn chapter_markup_is_xhtml_and_carries_the_section_id() {
    let blocks = [
        block(0, BlockKind::Paragraph, ("এক<br>দুই&nbsp;তিন", "এক দুই তিন")),
        block(1, BlockKind::Separator, ("", "")),
        block(2, BlockKind::Quote, ("<em>উক্তি</em>", "উক্তি")),
    ];
    let refs: Vec<&Block> = blocks.iter().collect();
    let page = chapter_page(&style(), (section(), &DisplayText::new("অধ্যায়")), &refs);
    assert!(page.contains(&format!("data-section-id=\"{}\"", section())));
    assert!(page.contains("<h1>অধ্যায়</h1>"));
    assert!(page.contains("<p>এক<br/>দুই&#160;তিন</p>"));
    assert!(page.contains("<hr/>"));
    assert!(page.contains("<blockquote><p><em>উক্তি</em></p></blockquote>"));
    assert!(!page.contains("<br>") && !page.contains("&nbsp;"));
}

#[test]
fn a_first_heading_equal_to_the_title_is_not_repeated() {
    let level = HeadingLevel::new(2).unwrap_or_else(|| unreachable!());
    let blocks = [
        block(0, BlockKind::Heading { level }, ("অধ্যায়  এক", "অধ্যায়  এক")),
        block(1, BlockKind::Paragraph, ("লেখা", "লেখা")),
    ];
    let refs: Vec<&Block> = blocks.iter().collect();
    let page = chapter_page(&style(), (section(), &DisplayText::new("অধ্যায় এক")), &refs);
    assert_eq!(
        page.matches("অধ্যায়").count(),
        2,
        "title element and the one heading"
    );
    assert_eq!(page.matches("<h1>").count(), 1);
    assert!(page.contains("<h1>অধ্যায়  এক</h1>"));
    assert!(!page.contains("<h2>"));
}

#[test]
fn heading_levels_are_shifted_below_the_page_title() {
    let level = HeadingLevel::new(1).unwrap_or_else(|| unreachable!());
    let blocks = [block(0, BlockKind::Heading { level }, ("ক", "ক"))];
    let refs: Vec<&Block> = blocks.iter().collect();
    let page = chapter_page(&style(), (section(), &DisplayText::new("খ")), &refs);
    assert!(page.contains("<h1>খ</h1>") && page.contains("<h2>ক</h2>"));
}

fn navigation() -> domain_structure::Navigation {
    use domain_structure::{
        FrontLabels, Navigation, PageBody, TocEntry, TocRules, attach, build_type_a,
    };
    use std::collections::BTreeMap;
    let entry = |path: &str, title: &str, depth| TocEntry {
        path: path.to_owned(),
        title: DisplayText::new(title),
        depth,
    };
    let entries = [entry("/p/0", "এক", 0), entry("/p/1", "দুই", 1)];
    let rules = TocRules {
        chapter_prefixes: vec!["/p/".to_owned()],
        cross_reference_prefixes: vec![],
    };
    let book = contracts_ids::BookId::from_uuid(Uuid::from_u128(1));
    let mut tree = build_type_a(book, &entries, &rules).tree;
    let pages: BTreeMap<String, PageBody> = ["/p/0", "/p/1"]
        .iter()
        .map(|p| {
            let id = domain_document::BlockId::derive("h", p, 0);
            ((*p).to_owned(), PageBody::Blocks(vec![id]))
        })
        .collect();
    attach(&mut tree, pages);
    let labels = FrontLabels {
        dedication: DisplayText::new("উ"),
        book_info: DisplayText::new("ত"),
    };
    Navigation::from_tree(&tree, &labels)
}

#[test]
fn the_contents_page_lists_body_entries_only() {
    let nav = navigation();
    let page = contents_page(&style(), &DisplayText::new("সূচিপত্র"), &nav.contents_page());
    assert_eq!(page.matches("<li ").count(), 2);
    assert!(page.contains("class=\"depth-1\""));
}
