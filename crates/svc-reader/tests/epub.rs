//! The EPUB structure reader on archives built in memory (EPUB 3 nav, EPUB 2 NCX, hostile ones).

use std::io::{Cursor, Write};

use svc_reader::epub::{Structure, parse};
use svc_reader::epub_error::EpubError;
use svc_reader::epub_zip::Limits;
use zip::CompressionMethod::{Deflated, Stored};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

type Failure = Box<dyn std::error::Error>;

const CONTAINER: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
 <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

const OPF3: &str = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>পথের পাঁচালী &amp; আরও</dc:title><dc:language>bn</dc:language>
 </metadata>
 <manifest>
  <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
  <item id="c1" href="text/ch%201.xhtml" media-type="application/xhtml+xml"/>
  <item id="c2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
  <item id="img" href="images/a.png" media-type="image/png"/>
 </manifest>
 <spine><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#;

const NAV: &str = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
<nav epub:type="toc"><ol>
 <li><a href="text/ch%201.xhtml">অধ্যায় ১</a>
  <ol><li><a href="text/ch%201.xhtml#s1">অংশ <span>এক</span></a></li></ol></li>
 <li><a href="text/ch2.xhtml">অধ্যায় ২</a></li>
</ol></nav>
<nav epub:type="landmarks"><ol><li><a href="text/ch2.xhtml">Start</a></li></ol></nav>
</body></html>"#;

const OPF2: &str = r#"<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Old</dc:title><dc:language>en</dc:language></metadata>
 <manifest>
  <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
  <item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
 </manifest>
 <spine toc="ncx"><itemref idref="c1"/></spine>
</package>"#;

const NCX: &str = r#"<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/"><navMap>
 <navPoint id="a"><navLabel><text>One</text></navLabel><content src="ch1.xhtml"/>
  <navPoint id="b"><navLabel><text>One A</text></navLabel><content src="ch1.xhtml#a"/></navPoint>
 </navPoint></navMap></ncx>"#;

fn build(entries: &[(&str, &str)]) -> Result<Vec<u8>, Failure> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let plain = SimpleFileOptions::default().compression_method(Stored);
    let packed = SimpleFileOptions::default().compression_method(Deflated);
    zip.start_file("mimetype", plain)?;
    zip.write_all(b"application/epub+zip")?;
    for (name, body) in entries {
        zip.start_file(*name, packed)?;
        zip.write_all(body.as_bytes())?;
    }
    Ok(zip.finish()?.into_inner())
}

fn epub3() -> Result<Vec<u8>, Failure> {
    build(&[
        ("META-INF/container.xml", CONTAINER),
        ("OEBPS/content.opf", OPF3),
        ("OEBPS/nav.xhtml", NAV),
        ("OEBPS/text/ch 1.xhtml", "<html/>"),
        ("OEBPS/text/ch2.xhtml", "<html/>"),
    ])
}

fn parsed(bytes: &[u8]) -> Result<Structure, Failure> {
    Ok(parse(bytes, Limits::default())?)
}

fn failure(bytes: &[u8]) -> Result<EpubError, Failure> {
    parse(bytes, Limits::default())
        .err()
        .ok_or_else(|| "expected a failure".into())
}

#[test]
fn an_epub3_gives_title_spine_and_a_nested_contents_from_the_nav_document() -> Result<(), Failure> {
    let found = parsed(&epub3()?)?;
    assert_eq!(
        (found.title.as_str(), found.language.as_str()),
        ("পথের পাঁচালী & আরও", "bn")
    );
    assert_eq!(found.opf_path, "OEBPS/content.opf");
    assert_eq!(
        found.spine,
        ["OEBPS/text/ch 1.xhtml", "OEBPS/text/ch2.xhtml"]
    );
    let toc: Vec<_> = found
        .toc
        .iter()
        .map(|entry| (entry.title.as_str(), entry.depth, entry.fragment.as_deref()))
        .collect();
    let expected = [
        ("অধ্যায় ১", 0, None),
        ("অংশ এক", 1, Some("s1")),
        ("অধ্যায় ২", 0, None),
    ];
    assert_eq!(toc, expected);
    assert_eq!(found.manifest.iter().filter(|item| item.nav).count(), 1);
    Ok(())
}

#[test]
fn an_epub2_gives_its_contents_from_the_ncx() -> Result<(), Failure> {
    let bytes = build(&[
        (
            "META-INF/container.xml",
            CONTAINER.replace("OEBPS/", "").as_str(),
        ),
        ("content.opf", OPF2),
        ("toc.ncx", NCX),
        ("ch1.xhtml", "<html/>"),
    ])?;
    let found = parsed(&bytes)?;
    assert_eq!(found.spine, ["ch1.xhtml"]);
    let toc: Vec<_> = found
        .toc
        .iter()
        .map(|e| (e.title.as_str(), e.depth))
        .collect();
    assert_eq!(toc, [("One", 0), ("One A", 1)]);
    Ok(())
}

#[test]
fn the_same_bytes_give_the_same_structure() -> Result<(), Failure> {
    let bytes = epub3()?;
    assert_eq!(parsed(&bytes)?, parsed(&bytes)?);
    Ok(())
}

#[test]
fn a_missing_container_or_a_non_zip_is_refused() -> Result<(), Failure> {
    assert_eq!(failure(b"not a zip")?, EpubError::NotAnEpub);
    let no_container = build(&[("OEBPS/content.opf", OPF3)])?;
    assert_eq!(failure(&no_container)?, EpubError::NoPackage);
    Ok(())
}

#[test]
fn a_spine_file_missing_from_the_archive_is_refused() -> Result<(), Failure> {
    let bytes = build(&[
        ("META-INF/container.xml", CONTAINER),
        ("OEBPS/content.opf", OPF3),
        ("OEBPS/nav.xhtml", NAV),
        ("OEBPS/text/ch2.xhtml", "<html/>"),
    ])?;
    assert_eq!(failure(&bytes)?, EpubError::BadReference);
    Ok(())
}

#[test]
fn unsafe_and_repeated_names_are_refused() -> Result<(), Failure> {
    let traversal = build(&[("META-INF/container.xml", CONTAINER), ("../evil.txt", "x")])?;
    assert_eq!(failure(&traversal)?, EpubError::UnsafeName);
    let twins = build(&[("a.xhtml", "x"), ("A.xhtml", "y")])?;
    assert_eq!(failure(&twins)?, EpubError::UnsafeName);
    Ok(())
}

#[test]
fn an_href_that_leaves_the_archive_is_refused() -> Result<(), Failure> {
    let evil = OPF3.replace("images/a.png", "../../etc/passwd");
    let bytes = build(&[
        ("META-INF/container.xml", CONTAINER),
        ("OEBPS/content.opf", &evil),
    ])?;
    assert_eq!(failure(&bytes)?, EpubError::BadReference);
    Ok(())
}

#[test]
fn the_entry_and_size_limits_hold() -> Result<(), Failure> {
    let bytes = epub3()?;
    let few = Limits {
        max_entries: 2,
        ..Limits::default()
    };
    assert_eq!(parse(&bytes, few).err(), Some(EpubError::TooManyEntries));
    let small = Limits {
        max_file: 10,
        ..Limits::default()
    };
    assert_eq!(parse(&bytes, small).err(), Some(EpubError::NoPackage));
    Ok(())
}

#[test]
fn malformed_xml_is_refused() -> Result<(), Failure> {
    let bytes = build(&[
        ("META-INF/container.xml", CONTAINER),
        ("OEBPS/content.opf", "<package><metadata></package>"),
    ])?;
    assert_eq!(failure(&bytes)?, EpubError::BadXml);
    Ok(())
}
