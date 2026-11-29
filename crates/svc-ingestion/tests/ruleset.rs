//! The ruleset loader on directories written for the test.

use std::fs;
use std::path::PathBuf;

use svc_ingestion::ruleset::{RulesetError, load};

type Failure = Box<dyn std::error::Error>;

fn dir(name: &str, files: &[(&str, &str)]) -> Result<PathBuf, Failure> {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ruleset-{name}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("lexicons"))?;
    for (file, text) in files {
        fs::write(root.join("lexicons").join(file), text)?;
    }
    Ok(root)
}

const ALL: [&str; 21] = [
    "dedication_markers",
    "info_keys",
    "front_headings",
    "chrome_phrases",
    "back_headings",
    "label_writer",
    "label_translator",
    "label_editor",
    "label_compiler",
    "label_adaptation",
    "label_publisher",
    "label_edition",
    "label_first_published",
    "label_original",
    "honorifics",
    "non_person",
    "publisher_words",
    "address_words",
    "month_2",
    "ordinal_1",
    "ordinal_2",
];

fn complete(name: &str) -> Result<PathBuf, Failure> {
    let files: Vec<(String, String)> = ALL
        .iter()
        .map(|n| (format!("{n}.txt"), format!("# {n}\nশব্দ{}\n", n.len())))
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    dir(name, &refs)
}

#[test]
fn a_complete_ruleset_builds_every_lexicon_set() -> Result<(), Failure> {
    let set = load(&complete("full")?)?;
    set.front()?;
    set.back()?;
    set.entity_rules()?;
    assert_eq!(set.hash.len(), 64);
    Ok(())
}

#[test]
fn the_hash_follows_the_content_not_the_order_of_writing() -> Result<(), Failure> {
    let a = load(&complete("hash-a")?)?.hash;
    let b = load(&complete("hash-b")?)?.hash;
    assert_eq!(a, b);
    let changed = complete("hash-c")?;
    fs::write(changed.join("lexicons/honorifics.txt"), "ডক্টর\n")?;
    assert_ne!(load(&changed)?.hash, a);
    Ok(())
}

#[test]
fn a_missing_lexicon_is_named() -> Result<(), Failure> {
    let set = load(&dir("missing", &[("info_keys.txt", "লেখক\n")])?)?;
    assert_eq!(
        set.front().err(),
        Some(RulesetError::Missing("dedication_markers".to_owned()))
    );
    Ok(())
}

#[test]
fn a_bad_line_names_its_file() -> Result<(), Failure> {
    let bad = dir("bad", &[("info_keys.txt", "লেখক\nলেখক\n")])?;
    assert!(
        matches!(load(&bad).err(), Some(RulesetError::Lexicon { name, .. }) if name == "info_keys")
    );
    Ok(())
}

#[test]
fn a_file_that_is_not_utf8_is_refused() -> Result<(), Failure> {
    let root = dir("utf8", &[])?;
    fs::write(root.join("lexicons/x.txt"), [0xff, 0xfe, 0x41])?;
    assert_eq!(
        load(&root).err(),
        Some(RulesetError::NotUtf8("x".to_owned()))
    );
    Ok(())
}

#[test]
fn files_that_are_not_lexicons_are_ignored() -> Result<(), Failure> {
    let root = dir("ignored", &[("notes.md", "x")])?;
    let set = load(&root)?;
    assert_eq!(
        set.lexicon("notes").err(),
        Some(RulesetError::Missing("notes".to_owned()))
    );
    Ok(())
}

#[test]
fn a_missing_directory_is_an_io_error() {
    let nowhere = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-such-ruleset");
    assert!(matches!(load(&nowhere).err(), Some(RulesetError::Io(_))));
}
