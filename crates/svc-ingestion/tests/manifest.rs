//! The manifest reader: a good file loads, anything else is refused with its reason.

use domain_compose::LeafState;
use svc_ingestion::manifest::{ManifestError, parse};

type Failure = Box<dyn std::error::Error>;

const GOOD: &str = r#"{
  "version": 1,
  "book": "00000000-0000-0000-0000-000000000007",
  "landing": {"url_key": "/books/b/", "sha256": "aa", "state": "text"},
  "toc": [{"path": "/lessons/a/", "title": "এক", "depth": 0}],
  "pages": [{"url_key": "/lessons/a/", "sha256": "bb", "state": "locked"}],
  "hints": {"title": "বই", "author": null}
}"#;

#[test]
fn a_good_manifest_loads() -> Result<(), Failure> {
    let m = parse(GOOD.as_bytes())?;
    assert_eq!(m.toc.len(), 1);
    assert_eq!(m.pages.first().map(|p| p.state), Some(LeafState::Locked));
    assert_eq!(m.landing.state, LeafState::Text);
    assert_eq!(
        m.hints.title.as_ref().map(domain_text::DisplayText::as_str),
        Some("বই")
    );
    assert!(m.hints.author.is_none());
    Ok(())
}

fn with(from: &str, to: &str) -> String {
    GOOD.replace(from, to)
}

#[test]
fn every_defect_is_refused_with_its_reason() {
    let cases = [
        ("not json".to_owned(), ManifestError::NotJson),
        (
            with("\"version\": 1", "\"version\": 2"),
            ManifestError::Version,
        ),
        (
            with("\"depth\": 0", "\"depth\": 300"),
            ManifestError::Field("depth"),
        ),
        (
            with("\"locked\"", "\"gone\""),
            ManifestError::State("gone".to_owned()),
        ),
        (
            with("\"hints\"", "\"extra\": 1, \"hints\""),
            ManifestError::Unknown("extra".to_owned()),
        ),
        (
            with("00000000-0000-0000-0000-000000000007", "nope"),
            ManifestError::Field("book"),
        ),
        (
            with("\"author\": null", "\"author\": 5"),
            ManifestError::Field("author"),
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(parse(input.as_bytes()).err(), Some(expected), "{input}");
    }
}

#[test]
fn a_file_over_the_cap_is_refused_unread() {
    let big = vec![b' '; svc_ingestion::manifest::MAX_BYTES + 1];
    assert_eq!(parse(&big).err(), Some(ManifestError::TooLarge));
}
