//! The EPUB container: mimetype first and stored without an extra field, reproducible bytes,
//! safe paths (INV-ING-024, REQ-ING-025).

use std::io::Read;

use domain_builders::{PackageError, PackageFile, write_package};

type Failure = Box<dyn std::error::Error>;

fn file(path: &str, text: &str) -> PackageFile {
    PackageFile {
        path: path.to_owned(),
        bytes: text.as_bytes().to_vec(),
    }
}

fn sample() -> Vec<PackageFile> {
    vec![
        file("META-INF/container.xml", "<container/>"),
        file("OEBPS/content.opf", &"<package/>".repeat(50)),
        file("OEBPS/text/a.xhtml", "<html>বাংলা</html>"),
    ]
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let pair = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([*pair.first()?, *pair.get(1)?]))
}

#[test]
fn mimetype_comes_first_stored_with_no_extra_field() -> Result<(), Failure> {
    let bytes = write_package(&sample())?;
    assert_eq!(bytes.get(..4), Some(&[0x50, 0x4b, 0x03, 0x04][..]));
    assert_eq!(u16_at(&bytes, 8), Some(0), "stored");
    assert_eq!(u16_at(&bytes, 26), Some(8), "name length");
    assert_eq!(u16_at(&bytes, 28), Some(0), "extra field length");
    assert_eq!(bytes.get(30..38), Some(&b"mimetype"[..]));
    assert_eq!(bytes.get(38..58), Some(&b"application/epub+zip"[..]));
    Ok(())
}

#[test]
fn equal_input_gives_equal_bytes_and_no_extra_fields_anywhere() -> Result<(), Failure> {
    let first = write_package(&sample())?;
    assert_eq!(first, write_package(&sample())?);
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(first))?;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        assert_eq!(entry.extra_data().map_or(0, |extra| extra.len()), 0);
        assert_eq!(entry.last_modified(), Some(zip::DateTime::default()));
    }
    Ok(())
}

#[test]
fn entries_keep_their_order_and_content() -> Result<(), Failure> {
    let bytes = write_package(&sample())?;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|name| name.ok().map(std::borrow::Cow::into_owned))
        .collect();
    assert_eq!(
        names,
        [
            "mimetype",
            "META-INF/container.xml",
            "OEBPS/content.opf",
            "OEBPS/text/a.xhtml"
        ]
    );
    let mut text = String::new();
    archive
        .by_name("OEBPS/text/a.xhtml")?
        .read_to_string(&mut text)?;
    assert_eq!(text, "<html>বাংলা</html>");
    Ok(())
}

#[test]
fn unsafe_repeated_and_reserved_paths_are_refused() {
    for bad in [
        "", "/abs", "a/../b", "a//b", "a\\b", "./a", "mimetype", "a\u{7}b",
    ] {
        assert_eq!(
            write_package(&[file(bad, "x")]),
            Err(PackageError::BadPath(bad.to_owned())),
            "{bad:?}"
        );
    }
    assert_eq!(
        write_package(&[file("A.xhtml", "x"), file("a.XHTML", "y")]),
        Err(PackageError::DuplicatePath("a.XHTML".to_owned()))
    );
}
