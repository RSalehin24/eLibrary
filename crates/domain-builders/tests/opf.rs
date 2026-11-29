//! The package document and container.xml: complete metadata, stable identifier, fixed
//! timestamp, escaping, and refusal of an inconsistent manifest (REQ-ING-025).

use contracts_ids::{BookId, VersionId};
use domain_builders::{
    Contributor, ManifestItem, OpfError, OpfMeta, Role, Series, container_xml, identifier, opf,
};
use domain_text::DisplayText;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn meta() -> OpfMeta {
    OpfMeta {
        identifier: "urn:uuid:00000000-0000-5000-8000-000000000001".to_owned(),
        title: DisplayText::new("বই <১> & \"আমি\""),
        language: "bn".to_owned(),
        contributors: vec![
            Contributor {
                name: DisplayText::new("লেখক এক"),
                role: Role::Author,
            },
            Contributor {
                name: DisplayText::new("অনুবাদক দুই"),
                role: Role::Translator,
            },
        ],
        publisher: Some(DisplayText::new("প্রকাশনী")),
        date: Some("2020-05-17".to_owned()),
        series: Some(Series {
            name: DisplayText::new("ধারা"),
            position: Some(3),
        }),
        modified: "2026-11-29T00:00:00Z".to_owned(),
    }
}

fn item(id: &str, (href, media): (&str, &str), properties: Option<&'static str>) -> ManifestItem {
    ManifestItem {
        id: id.to_owned(),
        href: href.to_owned(),
        media_type: media.to_owned(),
        properties,
    }
}

fn items() -> Vec<ManifestItem> {
    vec![
        item("nav", ("nav.xhtml", "application/xhtml+xml"), Some("nav")),
        item("ncx", ("toc.ncx", "application/x-dtbncx+xml"), None),
        item(
            "cover",
            ("images/cover.jpg", "image/jpeg"),
            Some("cover-image"),
        ),
        item("s1", ("text/a.xhtml", "application/xhtml+xml"), None),
    ]
}

fn spine() -> Vec<String> {
    vec!["s1".to_owned()]
}

#[test]
fn the_package_has_complete_metadata_and_the_manifest_roles() -> Result<(), Failure> {
    let doc = opf(&meta(), &items(), &spine())?;
    for expected in [
        "<dc:identifier id=\"book-id\">urn:uuid:00000000-0000-5000-8000-000000000001</dc:identifier>",
        "<dc:language>bn</dc:language>",
        "<dc:creator id=\"c1\">লেখক এক</dc:creator><meta refines=\"#c1\" property=\"role\" scheme=\"marc:relators\">aut</meta>",
        "<dc:contributor id=\"c2\">অনুবাদক দুই</dc:contributor><meta refines=\"#c2\" property=\"role\" scheme=\"marc:relators\">trl</meta>",
        "<dc:publisher>প্রকাশনী</dc:publisher>",
        "<dc:date>2020-05-17</dc:date>",
        "property=\"belongs-to-collection\" id=\"series\">ধারা</meta>",
        "property=\"group-position\">3</meta>",
        "<meta property=\"dcterms:modified\">2026-11-29T00:00:00Z</meta>",
        "properties=\"nav\"",
        "properties=\"cover-image\"",
        "<spine toc=\"ncx\"><itemref idref=\"s1\"/></spine>",
        "unique-identifier=\"book-id\" xml:lang=\"bn\"",
    ] {
        assert!(doc.contains(expected), "missing {expected}\n{doc}");
    }
    Ok(())
}

#[test]
fn text_is_escaped_and_output_is_deterministic() -> Result<(), Failure> {
    let doc = opf(&meta(), &items(), &spine())?;
    assert!(doc.contains("<dc:title>বই &lt;১&gt; &amp; &quot;আমি&quot;</dc:title>"));
    assert_eq!(doc, opf(&meta(), &items(), &spine())?);
    Ok(())
}

#[test]
fn optional_metadata_is_left_out_when_absent() -> Result<(), Failure> {
    let mut bare = meta();
    bare.publisher = None;
    bare.date = None;
    bare.series = None;
    bare.contributors.clear();
    let doc = opf(&bare, &items(), &spine())?;
    for absent in [
        "dc:publisher",
        "dc:date",
        "belongs-to-collection",
        "dc:creator",
    ] {
        assert!(!doc.contains(absent), "{absent}");
    }
    Ok(())
}

#[test]
fn bad_metadata_is_refused() {
    let mut m = meta();
    m.modified = "2026-11-29".to_owned();
    assert_eq!(
        opf(&m, &items(), &spine()),
        Err(OpfError::BadTimestamp("2026-11-29".to_owned()))
    );
    let mut m = meta();
    m.date = Some("17/05/2020".to_owned());
    assert_eq!(
        opf(&m, &items(), &spine()),
        Err(OpfError::BadDate("17/05/2020".to_owned()))
    );
    let mut m = meta();
    m.language = " ".to_owned();
    assert_eq!(opf(&m, &items(), &spine()), Err(OpfError::EmptyLanguage));
}

#[test]
fn an_inconsistent_manifest_or_spine_is_refused() {
    let mut dup = items();
    dup.push(item("s1", ("text/b.xhtml", "application/xhtml+xml"), None));
    assert_eq!(
        opf(&meta(), &dup, &spine()),
        Err(OpfError::DuplicateId("s1".to_owned()))
    );
    assert_eq!(
        opf(&meta(), &items(), &["zz".to_owned()]),
        Err(OpfError::UnknownSpineId("zz".to_owned()))
    );
    assert_eq!(opf(&meta(), &items(), &[]), Err(OpfError::EmptySpine));
    let mut bad = items();
    bad.push(item("1x", ("t.xhtml", "application/xhtml+xml"), None));
    assert_eq!(
        opf(&meta(), &bad, &spine()),
        Err(OpfError::BadId("1x".to_owned()))
    );
}

#[test]
fn the_identifier_is_a_version_5_uuid_of_book_and_version() {
    let book = BookId::from_uuid(Uuid::from_u128(1));
    let v1 = VersionId::from_uuid(Uuid::from_u128(10));
    let v2 = VersionId::from_uuid(Uuid::from_u128(11));
    let id = identifier(book, v1);
    assert!(id.starts_with("urn:uuid:"));
    assert_eq!(id, identifier(book, v1));
    assert_ne!(id, identifier(book, v2));
    assert_ne!(id, identifier(BookId::from_uuid(Uuid::from_u128(2)), v1));
    let parsed = Uuid::parse_str(id.trim_start_matches("urn:uuid:"));
    assert_eq!(parsed.map(|u| u.get_version_num()).ok(), Some(5));
}

#[test]
fn container_xml_points_at_the_package() {
    let doc = container_xml("OEBPS/content.opf");
    assert!(
        doc.contains(
            "full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\""
        )
    );
    assert!(doc.contains("urn:oasis:names:tc:opendocument:xmlns:container"));
}
