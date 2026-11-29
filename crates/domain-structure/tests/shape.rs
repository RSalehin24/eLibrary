//! Shape classification: which strategy a book takes (structure README, "Shapes").

use contracts_ids::BookId;
use domain_document::{Block, BlockKind, HeadingLevel, Origin, PageRef, SectionKind, SectionTree};
use domain_html::{Profile, sanitize};
use domain_structure::{
    BoundaryRules, Nesting, Shape, TocEntry, TocRules, build_type_a, classify_shape,
};
use domain_text::DisplayText;
use uuid::Uuid;

fn tree(entries: &[(&str, u8)]) -> SectionTree {
    let entries: Vec<TocEntry> = entries
        .iter()
        .map(|(path, depth)| TocEntry {
            path: (*path).to_owned(),
            title: DisplayText::new(path),
            depth: *depth,
        })
        .collect();
    let rules = TocRules {
        chapter_prefixes: vec!["/p/".to_owned()],
        cross_reference_prefixes: Vec::new(),
    };
    build_type_a(BookId::from_uuid(Uuid::from_u128(1)), &entries, &rules).tree
}

fn block(n: u32, kind: BlockKind, text: &str) -> Block {
    let origin = Origin {
        page: PageRef {
            url_key: "/b".to_owned(),
            sha256: "ab".to_owned(),
        },
        dom_path: format!("p[{n}]"),
        ordinal: n,
    };
    let html = sanitize(Profile::Preview, &format!("<p>{text}</p>"));
    Block::new(
        origin,
        kind,
        (
            DisplayText::new(text),
            html.unwrap_or_else(|_| unreachable!()),
        ),
    )
}

fn classify(toc: &SectionTree, blocks: &[Block]) -> Shape {
    classify_shape(toc, blocks, &BoundaryRules::default())
}

#[test]
fn a_contents_list_is_flat_nested_or_mixed() {
    let flat = tree(&[("/p/1", 0), ("/p/2", 0)]);
    let nested = tree(&[("/p/1", 0), ("/p/1a", 1), ("/p/2", 0), ("/p/2a", 1)]);
    let mixed = tree(&[("/p/1", 0), ("/p/1a", 1), ("/p/2", 0)]);
    assert_eq!(classify(&flat, &[]), Shape::Toc(Nesting::FlatLessons));
    assert_eq!(
        classify(&nested, &[]),
        Shape::Toc(Nesting::LessonTopicNested)
    );
    assert_eq!(
        classify(&mixed, &[]),
        Shape::Toc(Nesting::MixedLessonsAndTopics)
    );
}

#[test]
fn parts_above_the_lessons_make_it_sectioned_with_the_lessons_nesting() {
    let mut toc = tree(&[("/p/1", 0), ("/p/1a", 1), ("/p/2", 0)]);
    let Some(first) = toc.body.first().cloned() else {
        return;
    };
    let mut part = first.clone();
    part.kind = SectionKind::Part;
    part.children = std::mem::take(&mut toc.body);
    toc.body = vec![part];
    assert_eq!(
        classify(&toc, &[]),
        Shape::Sectioned(Nesting::MixedLessonsAndTopics)
    );
}

#[test]
fn without_a_list_headings_decide_between_split_and_flow() {
    let level = HeadingLevel::new(2).unwrap_or_else(|| unreachable!());
    let empty = tree(&[]);
    let prose = |n| block(n, BlockKind::Paragraph, &"শব্দ ".repeat(30));
    let split = [block(0, BlockKind::Heading { level }, "এক"), prose(1)];
    assert_eq!(classify(&empty, &split), Shape::SinglePageHeadingSplit);
    assert_eq!(
        classify(&empty, &[prose(0), prose(1)]),
        Shape::SinglePageFlow
    );
    assert_eq!(classify(&empty, &[]), Shape::NoPublicBody);
}
