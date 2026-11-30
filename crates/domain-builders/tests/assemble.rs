//! A whole package from a curated document: page order, manifest and spine agree with the tree,
//! every link resolves, equal input gives equal bytes and the archive reads back (REQ-ING-015,
//! 025; INV-ING-015, 024).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use contracts_ids::{BookId, SectionId, VersionId};
use domain_builders::{
    BookMeta, BuildError, BuildInput, Contributor, Cover, Font, Labels, PackageFile, Role,
    assemble, check_well_formed, page_href, write_package,
};
use domain_document::{Block, BlockKind, FrontKind, FrontSlot, Origin, PageRef, SectionTree};
use domain_html::{Profile, sanitize};
use domain_structure::{PageBody, TocEntry, TocRules, attach, build_type_a};
use domain_text::DisplayText;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn block(path: &str, text: &str) -> Block {
    let origin = Origin {
        page: PageRef {
            url_key: path.to_owned(),
            sha256: "ab".to_owned(),
        },
        dom_path: format!("p[{path}]"),
        ordinal: 0,
    };
    let html = sanitize(Profile::Inline, text).unwrap_or_else(|_| unreachable!());
    Block::new(origin, BlockKind::Paragraph, (DisplayText::new(text), html))
}

struct Fixture {
    tree: SectionTree,
    blocks: Vec<Block>,
    meta: BookMeta,
    labels: Labels,
}

fn toc_tree() -> (SectionTree, Vec<Block>) {
    let book = BookId::from_uuid(Uuid::from_u128(1));
    let entries: Vec<TocEntry> = [("/p/0", "এক", 0), ("/p/1", "এক-ক", 1), ("/p/2", "দুই", 0)]
        .iter()
        .map(|(path, title, depth)| TocEntry {
            path: (*path).to_owned(),
            title: DisplayText::new(title),
            depth: *depth,
        })
        .collect();
    let rules = TocRules {
        chapter_prefixes: vec!["/p/".to_owned()],
        cross_reference_prefixes: vec![],
    };
    let mut tree = build_type_a(book, &entries, &rules).tree;
    let blocks: Vec<Block> = ["/p/0", "/p/1", "/p/2"]
        .iter()
        .map(|path| block(path, &format!("লেখা {path}<br>লাইন")))
        .collect();
    let pages: BTreeMap<String, PageBody> = ["/p/0", "/p/1", "/p/2"]
        .iter()
        .zip(&blocks)
        .map(|(path, b)| ((*path).to_owned(), PageBody::Blocks(vec![b.id])))
        .collect();
    attach(&mut tree, pages);
    (tree, blocks)
}

fn book_meta() -> BookMeta {
    BookMeta {
        title: DisplayText::new("বইয়ের নাম"),
        language: "bn".to_owned(),
        contributors: vec![Contributor {
            name: DisplayText::new("লেখক"),
            role: Role::Author,
        }],
        publisher: None,
        date: None,
        series: None,
        modified: "2026-11-29T00:00:00Z".to_owned(),
    }
}

fn labels() -> Labels {
    Labels {
        contents: DisplayText::new("সূচিপত্র"),
        dedication: DisplayText::new("উৎসর্গ"),
        book_info: DisplayText::new("বই বিষয়ক তথ্য"),
        others: DisplayText::new("অন্যান্য"),
    }
}

fn fixture() -> Fixture {
    let (mut tree, mut blocks) = toc_tree();
    let dedication = block("front", "প্রিয়জনকে");
    tree.front = vec![FrontSlot {
        id: SectionId::from_uuid(Uuid::from_u128(77)),
        kind: FrontKind::Dedication,
        title: None,
        blocks: vec![dedication.id],
    }];
    blocks.push(dedication);
    Fixture {
        tree,
        blocks,
        meta: book_meta(),
        labels: labels(),
    }
}

fn input<'a>(f: &'a Fixture, cover: Option<&'a Cover>, fonts: &'a [Font]) -> BuildInput<'a> {
    BuildInput {
        book: BookId::from_uuid(Uuid::from_u128(1)),
        version: VersionId::from_uuid(Uuid::from_u128(2)),
        meta: &f.meta,
        labels: &f.labels,
        tree: &f.tree,
        blocks: &f.blocks,
        book_info: &[],
        cover,
        fonts,
    }
}

fn text_of<'a>(files: &'a [PackageFile], path: &str) -> Option<&'a str> {
    files
        .iter()
        .find(|f| f.path == path)
        .and_then(|f| std::str::from_utf8(&f.bytes).ok())
}

fn all_hrefs(doc: &str) -> Vec<String> {
    doc.split("href=\"")
        .skip(1)
        .filter_map(|p| p.split('"').next().map(str::to_owned))
        .collect()
}

#[test]
fn files_start_with_the_fixed_head() -> Result<(), Failure> {
    let f = fixture();
    let files = assemble(&input(&f, None, &[]))?;
    let paths: Vec<&str> = files.iter().map(|p| p.path.as_str()).take(5).collect();
    assert_eq!(
        paths,
        [
            "META-INF/container.xml",
            "OEBPS/content.opf",
            "OEBPS/nav.xhtml",
            "OEBPS/toc.ncx",
            "OEBPS/style.css"
        ]
    );
    Ok(())
}

#[test]
fn the_spine_follows_the_page_order() -> Result<(), Failure> {
    let f = fixture();
    let files = assemble(&input(&f, None, &[]))?;
    let opf = text_of(&files, "OEBPS/content.opf").unwrap_or_default();
    let spine: Vec<&str> = opf
        .split("<itemref idref=\"")
        .skip(1)
        .filter_map(|p| p.split('"').next())
        .collect();
    assert_eq!(spine.first(), Some(&"title"));
    assert_eq!(
        spine.get(1).map(|id| id.starts_with("s-")),
        Some(true),
        "dedication before contents"
    );
    assert_eq!(spine.get(2), Some(&"contents"));
    assert_eq!(
        spine.len(),
        6,
        "title, dedication, contents, three chapters"
    );
    Ok(())
}

/// The `href` values of `doc` that name package files, resolved against `base`.
fn local_targets(doc: &str, base: &str) -> Vec<String> {
    all_hrefs(doc)
        .into_iter()
        .filter(|h| {
            std::path::Path::new(h)
                .extension()
                .is_some_and(|e| e == "xhtml")
        })
        .map(|h| format!("{base}{h}"))
        .collect()
}

#[test]
fn every_manifest_item_exists_and_every_link_resolves() -> Result<(), Failure> {
    let f = fixture();
    let files = assemble(&input(&f, None, &[]))?;
    let present: BTreeSet<&str> = files.iter().map(|p| p.path.as_str()).collect();
    let opf = text_of(&files, "OEBPS/content.opf").unwrap_or_default();
    let manifest = opf
        .split("<item ")
        .skip(1)
        .filter_map(|p| p.split("href=\"").nth(1)?.split('"').next());
    let missing: Vec<String> = manifest
        .map(|href| format!("OEBPS/{href}"))
        .chain(local_targets(
            text_of(&files, "OEBPS/nav.xhtml").unwrap_or_default(),
            "OEBPS/",
        ))
        .chain(local_targets(
            text_of(&files, "OEBPS/text/contents.xhtml").unwrap_or_default(),
            "OEBPS/text/",
        ))
        .filter(|path| !present.contains(path.as_str()))
        .collect();
    assert_eq!(missing, Vec::<String>::new());
    Ok(())
}

#[test]
fn chapter_files_are_named_by_section_id_and_carry_it() -> Result<(), Failure> {
    let f = fixture();
    let files = assemble(&input(&f, None, &[]))?;
    for (_, node) in f.tree.nodes() {
        let path = format!("OEBPS/{}", page_href(node.id));
        let doc = text_of(&files, &path).unwrap_or_default();
        assert!(
            doc.contains(&format!("data-section-id=\"{}\"", node.id)),
            "{path}"
        );
        assert!(doc.contains("লাইন") && doc.contains("<br/>"));
    }
    Ok(())
}

#[test]
fn the_cover_is_packaged_and_referenced() -> Result<(), Failure> {
    let f = fixture();
    let cover = Cover {
        bytes: vec![0xff, 0xd8, 0xff],
        media_type: "image/jpeg".to_owned(),
    };
    let files = assemble(&input(&f, Some(&cover), &[]))?;
    let page = text_of(&files, "OEBPS/text/cover.xhtml").unwrap_or_default();
    assert!(page.contains("../images/cover.jpg"));
    assert!(
        files
            .iter()
            .any(|p| p.path == "OEBPS/images/cover.jpg" && p.bytes == [0xff, 0xd8, 0xff])
    );
    let opf = text_of(&files, "OEBPS/content.opf").unwrap_or_default();
    assert!(opf.contains("properties=\"cover-image\"") && opf.contains("id=\"cover-page\""));
    Ok(())
}

#[test]
fn fonts_are_packaged_and_declared_in_the_stylesheet() -> Result<(), Failure> {
    let f = fixture();
    let font = |name: &str, byte: u8| Font {
        file_name: name.to_owned(),
        bytes: vec![byte],
    };
    let fonts = [
        font("NotoSerifBengali-Regular.ttf", 1),
        font("NotoSerifBengali-Bold.ttf", 2),
    ];
    let files = assemble(&input(&f, None, &fonts))?;
    let css = text_of(&files, "OEBPS/style.css").unwrap_or_default();
    assert!(css.contains("font-weight:700;src:url(\"fonts/NotoSerifBengali-Bold.ttf\")"));
    assert!(css.contains("font-weight:400;src:url(\"fonts/NotoSerifBengali-Regular.ttf\")"));
    assert!(
        files
            .iter()
            .any(|p| p.path == "OEBPS/fonts/NotoSerifBengali-Bold.ttf")
    );
    Ok(())
}

#[test]
fn equal_input_gives_equal_archives_that_read_back() -> Result<(), Failure> {
    let f = fixture();
    let first = write_package(&assemble(&input(&f, None, &[]))?)?;
    assert_eq!(first, write_package(&assemble(&input(&f, None, &[]))?)?);
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(first))?;
    let mut mimetype = String::new();
    archive.by_name("mimetype")?.read_to_string(&mut mimetype)?;
    assert_eq!(mimetype, "application/epub+zip");
    assert!(archive.by_name("OEBPS/content.opf").is_ok());
    Ok(())
}

#[test]
fn a_placed_block_that_was_not_given_is_an_error() {
    let mut f = fixture();
    let dropped = f.blocks.pop().map(|b| b.id);
    assert_eq!(
        assemble(&input(&f, None, &[])).err(),
        dropped.map(BuildError::MissingBlock)
    );
    let f = fixture();
    let bad = Cover {
        bytes: vec![],
        media_type: "image/gif".to_owned(),
    };
    assert_eq!(
        assemble(&input(&f, Some(&bad), &[])).err(),
        Some(BuildError::BadCoverType("image/gif".to_owned()))
    );
}

#[test]
fn every_xml_file_the_builder_writes_is_well_formed() -> Result<(), Failure> {
    let f = fixture();
    let files = assemble(&input(&f, None, &[]))?;
    let xml = ["xml", "xhtml", "opf", "ncx"];
    let checked: Vec<&PackageFile> = files
        .iter()
        .filter(|file| {
            let extension = std::path::Path::new(&file.path).extension();
            extension.is_some_and(|e| xml.iter().any(|x| e == *x))
        })
        .collect();
    assert!(checked.len() >= 6, "container, opf, nav, ncx and pages");
    for file in checked {
        let text = std::str::from_utf8(&file.bytes)?;
        let verdict = check_well_formed(text);
        assert_eq!(verdict, Ok(()), "{}", file.path);
    }
    Ok(())
}
