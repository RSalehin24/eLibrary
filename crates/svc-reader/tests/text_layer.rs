//! The text layer against the shared fixtures (TST-RDR-025). The fixture file was produced by an
//! independent implementation of the rules (Python's HTML parser and `unicodedata`); the browser
//! renderer is checked against the same file when it exists.

use serde::Deserialize;
use svc_reader::text_layer::{text_layer, utf16_len};

type Failure = Box<dyn std::error::Error>;

#[derive(Deserialize)]
struct Case {
    name: String,
    html: String,
    text: String,
    utf16: usize,
}

#[test]
fn every_fixture_gives_the_same_text_and_offsets() -> Result<(), Failure> {
    let cases: Vec<Case> = serde_json::from_str(include_str!("fixtures/text-layer.json"))?;
    assert!(cases.len() >= 10);
    let wrong: Vec<&str> = cases
        .iter()
        .filter(|case| {
            let found = text_layer(&case.html);
            found != case.text || utf16_len(&found) != case.utf16
        })
        .map(|case| case.name.as_str())
        .collect();
    assert_eq!(wrong, Vec::<&str>::new());
    Ok(())
}
