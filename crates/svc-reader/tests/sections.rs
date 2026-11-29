//! Sections of a reading copy built from EPUBs made in memory: body extraction, link rewriting,
//! images, the text layer and determinism.

use std::io::{Cursor, Write};

use svc_reader::epub::parse;
use svc_reader::epub_error::EpubError;
use svc_reader::epub_zip::Limits;
use svc_reader::hash::sha256_hex;
use svc_reader::section_id::section_id;
use svc_reader::sections::{Body, build_body};
use uuid::Uuid;
use zip::CompressionMethod::{Deflated, Stored};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

type Failure = Box<dyn std::error::Error>;

const BOOK: Uuid = Uuid::from_u128(0xb00c);
const PNG: [u8; 12] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];

const CONTAINER: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
 <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

const OPF: &str = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>বই</dc:title><dc:language>bn</dc:language></metadata>
 <manifest>
  <item id="c1" href="text/c1.xhtml" media-type="application/xhtml+xml"/>
  <item id="c2" href="text/c2.xhtml" media-type="application/xhtml+xml"/>
  <item id="img" href="images/a.png" media-type="image/png"/>
  <item id="unused" href="images/unused.png" media-type="image/png"/>
  <item id="fake" href="images/fake.png" media-type="image/png"/>
  <item id="vec" href="images/v.svg" media-type="image/svg+xml"/>
 </manifest>
 <spine><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#;

const C1: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Hidden title</title><style>p{color:red}</style></head>
<body><h1 id="top">প্রথম</h1><a id="here"/><p>আমি <a href="c2.xhtml#n1">পরের</a> <a href="http://e.example/">বাইরে</a>
<img src="../images/a.png" alt="ছবি"/><img src="../images/fake.png"/><img src="../images/v.svg"/></p>
<script>alert(1)</script></body></html>"#;

const C2: &str = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p id="n1">দ্বিতীয়<br/>লাইন <a href="c1.xhtml#top">ফিরে</a></p></body></html>"#;

fn epub(extra: &[(&str, &[u8])]) -> Result<Vec<u8>, Failure> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "mimetype",
        SimpleFileOptions::default().compression_method(Stored),
    )?;
    zip.write_all(b"application/epub+zip")?;
    let packed = SimpleFileOptions::default().compression_method(Deflated);
    let files: [(&str, &[u8]); 8] = [
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", OPF.as_bytes()),
        ("OEBPS/text/c1.xhtml", C1.as_bytes()),
        ("OEBPS/text/c2.xhtml", C2.as_bytes()),
        ("OEBPS/images/a.png", &PNG),
        (
            "OEBPS/images/unused.png",
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 9],
        ),
        ("OEBPS/images/fake.png", b"not a png"),
        (
            "OEBPS/images/v.svg",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        ),
    ];
    for (name, body) in files.iter().chain(extra) {
        zip.start_file(*name, packed)?;
        zip.write_all(body)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn body_of(bytes: &[u8]) -> Result<Body, Failure> {
    let structure = parse(bytes, Limits::default())?;
    Ok(build_body(BOOK, bytes, &structure)?)
}

fn first_and_second() -> (Uuid, Uuid) {
    (
        section_id(BOOK, "OEBPS/text/c1.xhtml"),
        section_id(BOOK, "OEBPS/text/c2.xhtml"),
    )
}

#[test]
fn sections_come_in_spine_order_with_stable_ids() -> Result<(), Failure> {
    let body = body_of(&epub(&[])?)?;
    let ids: Vec<Uuid> = body.sections.iter().map(|section| section.id).collect();
    let (one, two) = first_and_second();
    assert_eq!(ids, [one, two]);
    Ok(())
}

#[test]
fn links_are_rewritten_and_everything_unsafe_is_gone() -> Result<(), Failure> {
    let body = body_of(&epub(&[])?)?;
    let (_, two) = first_and_second();
    let image = sha256_hex(&PNG);
    let first = body
        .sections
        .first()
        .ok_or("no first section")?
        .html
        .as_str();
    assert!(
        first.starts_with("<h1 id=\"top\">প্রথম</h1><a id=\"here\"></a><p>"),
        "{first}"
    );
    assert!(
        first.contains(&format!("<a href=\"#section:{two}#n1\">পরের</a>")),
        "{first}"
    );
    assert!(
        first.contains(&format!("<img src=\"#resource:{image}\" alt=\"ছবি\">")),
        "{first}"
    );
    Ok(())
}

#[test]
fn nothing_unsafe_or_unusable_survives() -> Result<(), Failure> {
    let body = body_of(&epub(&[])?)?;
    let first = body
        .sections
        .first()
        .ok_or("no first section")?
        .html
        .as_str();
    for gone in [
        "Hidden title",
        "color",
        "script",
        "e.example",
        "fake",
        ".svg",
        "alert",
    ] {
        assert!(!first.contains(gone), "{gone} in {first}");
    }
    Ok(())
}

#[test]
fn the_second_chapter_links_back_to_the_first() -> Result<(), Failure> {
    let body = body_of(&epub(&[])?)?;
    let (one, _) = first_and_second();
    let second = body.sections.get(1).ok_or("no second section")?;
    assert!(
        second
            .html
            .as_str()
            .contains(&format!("href=\"#section:{one}#top\""))
    );
    Ok(())
}

#[test]
fn text_layers_follow_the_sanitized_html() -> Result<(), Failure> {
    let body = body_of(&epub(&[])?)?;
    let second = body.sections.get(1).ok_or("no second section")?;
    assert_eq!(second.text, "দ্বিতীয়\nলাইন ফিরে\n");
    Ok(())
}

#[test]
fn only_images_that_a_section_uses_are_packaged_with_their_real_media_type() -> Result<(), Failure>
{
    let body = body_of(&epub(&[])?)?;
    let [only] = body.resources.as_slice() else {
        return Err(format!("expected one image, got {}", body.resources.len()).into());
    };
    assert_eq!(only.id, sha256_hex(&PNG));
    assert_eq!(only.media_type, "image/png");
    assert_eq!(only.bytes, PNG);
    Ok(())
}

#[test]
fn two_runs_give_the_same_body() -> Result<(), Failure> {
    let bytes = epub(&[])?;
    assert_eq!(body_of(&bytes)?, body_of(&bytes)?);
    Ok(())
}

#[test]
fn a_spine_document_that_is_not_utf8_fails_the_build() -> Result<(), Failure> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "mimetype",
        SimpleFileOptions::default().compression_method(Stored),
    )?;
    zip.write_all(b"application/epub+zip")?;
    let packed = SimpleFileOptions::default().compression_method(Deflated);
    let opf = OPF.replace("text/c2.xhtml", "text/c1.xhtml");
    for (name, body) in [
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/text/c1.xhtml", &[0xFF, 0xFE, 0x3C][..]),
    ] {
        zip.start_file(name, packed)?;
        zip.write_all(body)?;
    }
    let bytes = zip.finish()?.into_inner();
    let structure = parse(&bytes, Limits::default())?;
    assert_eq!(build_body(BOOK, &bytes, &structure), Err(EpubError::BadXml));
    Ok(())
}
