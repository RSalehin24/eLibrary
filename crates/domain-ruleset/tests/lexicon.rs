//! Lexicon rules: spelling, whole-token matching and the negative example (rulesets README).

use domain_ruleset::{Lexicon, LexiconIssue, LexiconIssueKind};

type Failure = Box<dyn std::error::Error>;

fn roles() -> Result<Lexicon, Failure> {
    Lexicon::parse("roles", "# role labels\nলেখক\nঅনুবাদক\n\nসম্পাদক\nপ্রথম প্রকাশ\n")
        .map_err(|e| format!("{e:?}").into())
}

#[test]
fn whole_tokens_match_and_longer_words_do_not() -> Result<(), Failure> {
    let lexicon = roles()?;
    assert!(lexicon.is_exactly("লেখক"));
    assert!(lexicon.occurs_in("লেখক: রবীন্দ্রনাথ"));
    // negative examples: a longer word that contains an entry is not the entry
    assert!(!lexicon.occurs_in("লেখকগণ"));
    assert!(!lexicon.is_exactly("লেখকগণ"));
    // a phrase matches only as consecutive whole tokens
    assert!(lexicon.occurs_in("এটি প্রথম প্রকাশ হলো"));
    assert!(!lexicon.occurs_in("প্রথম একটি প্রকাশ"));
    assert!(!lexicon.occurs_in("প্রথমা প্রকাশ"));
    Ok(())
}

#[test]
fn matching_ignores_case_digit_form_and_joiners_of_the_text() -> Result<(), Failure> {
    let lexicon = Lexicon::parse("e", "Edition 2\n").map_err(|e| format!("{e:?}"))?;
    assert!(lexicon.occurs_in("the EDITION ২ copy"));
    Ok(())
}

#[test]
fn bad_lines_are_reported_with_their_line_numbers() {
    let text = "লেখক\nলেখক\n\u{09b2}\u{09c7}\u{200d}খক\n***\n";
    let issues = Lexicon::parse("bad", text).err().unwrap_or_default();
    assert_eq!(
        issues,
        [
            LexiconIssue {
                line: 2,
                kind: LexiconIssueKind::Duplicate
            },
            LexiconIssue {
                line: 3,
                kind: LexiconIssueKind::HasJoiner
            },
            LexiconIssue {
                line: 4,
                kind: LexiconIssueKind::Empty
            },
        ]
    );
}

#[test]
fn a_decomposed_entry_is_not_nfc() {
    // U+09DC (ড়) decomposes under NFC to U+09A1 U+09BC.
    let issues = Lexicon::parse("n", "\u{09dc}\n").err().unwrap_or_default();
    assert_eq!(
        issues,
        [LexiconIssue {
            line: 1,
            kind: LexiconIssueKind::NotNfc
        }]
    );
}
