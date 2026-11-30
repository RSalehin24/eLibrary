//! The ruleset loader on directories written for the test.

use std::fs;
use std::path::PathBuf;

use svc_ingestion::ruleset::{RulesetError, load};

type Failure = Box<dyn std::error::Error>;

const SETTINGS: &str = r#"{"version":"1.0.0","normalizer_version":1,"thresholds":{"min_template_margin":3,"min_chapter_chars":10}}"#;
const LABELS_BN: &str =
    r#"{"contents":"সূচিপত্র","dedication":"উৎসর্গ","book_info":"বই বিষয়ক তথ্য","others":"অন্যান্য"}"#;
const LABELS_EN: &str = r#"{"contents":"Contents","dedication":"Dedication","book_info":"Book information","others":"Others"}"#;

fn dir(name: &str, files: &[(&str, &str)]) -> Result<PathBuf, Failure> {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ruleset-{name}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("lexicons"))?;
    fs::write(root.join("ruleset.json"), SETTINGS)?;
    fs::write(root.join("labels_bn.json"), LABELS_BN)?;
    fs::write(root.join("labels_en.json"), LABELS_EN)?;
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
fn a_missing_directory_names_its_first_missing_file() {
    let nowhere = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-such-ruleset");
    assert_eq!(
        load(&nowhere).err(),
        Some(RulesetError::Missing("ruleset.json".to_owned()))
    );
}

#[test]
fn settings_labels_and_templates_are_read() -> Result<(), Failure> {
    let root = complete("json")?;
    fs::create_dir_all(root.join("templates"))?;
    let templates = r#"{"templates":[{"id":"t1","prior":2,"slots":[{"kind":"title"},{"kind":"series"},{"kind":"credits","roles":["writer","translator"]}]}]}"#;
    fs::write(root.join("templates/a.json"), templates)?;
    let set = load(&root)?;
    let settings = &set.settings;
    assert_eq!(
        (
            settings.version.as_str(),
            settings.min_template_margin,
            settings.min_chapter_chars
        ),
        ("1.0.0", 3, 10)
    );
    assert_eq!(
        set.labels.get("en").map(|l| l.contents.as_str()),
        Some("Contents")
    );
    assert_eq!(
        set.labels.get("bn").map(|l| l.dedication.as_str()),
        Some("উৎসর্গ")
    );
    let first = set
        .templates
        .first()
        .map(|t| (t.id.as_str(), t.slots.len(), t.prior));
    assert_eq!((set.templates.len(), first), (1, Some(("t1", 3, 2))));
    Ok(())
}

/// The error of a complete ruleset whose `file` was replaced by `text`.
fn refused_with(name: &str, (file, text): (&str, &str)) -> Result<Option<RulesetError>, Failure> {
    let root = complete(name)?;
    if let Some(parent) = root.join(file).parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(root.join(file), text)?;
    Ok(load(&root).err())
}

fn names_file(error: Option<RulesetError>, expected: &str) -> bool {
    matches!(error, Some(RulesetError::File { name, .. }) if name == expected)
}

#[test]
fn a_wrong_normalizer_an_unknown_key_and_bad_bounds_name_their_file() -> Result<(), Failure> {
    let wrong = SETTINGS.replace("\"normalizer_version\":1", "\"normalizer_version\":99");
    assert!(names_file(
        refused_with("norm", ("ruleset.json", &wrong))?,
        "ruleset.json"
    ));
    let extra = SETTINGS.replace("\"version\"", "\"flag\":true,\"version\"");
    assert!(names_file(
        refused_with("extra", ("ruleset.json", &extra))?,
        "ruleset.json"
    ));
    let margin = SETTINGS.replace("\"min_template_margin\":3", "\"min_template_margin\":-1");
    assert!(names_file(
        refused_with("margin", ("ruleset.json", &margin))?,
        "ruleset.json"
    ));
    let blank = LABELS_EN.replace("Contents", "  ");
    assert!(names_file(
        refused_with("blank", ("labels_en.json", &blank))?,
        "labels_en.json"
    ));
    Ok(())
}

#[test]
fn bad_templates_are_refused() -> Result<(), Failure> {
    let twice = r#"{"templates":[{"id":"a","prior":0,"slots":[{"kind":"title"}]},{"id":"a","prior":0,"slots":[{"kind":"series"}]}]}"#;
    assert!(names_file(
        refused_with("twice", ("templates/x.json", twice))?,
        "templates/x.json"
    ));
    let none = r#"{"templates":[{"id":"a","prior":0,"slots":[]}]}"#;
    assert!(names_file(
        refused_with("noslots", ("templates/x.json", none))?,
        "templates/x.json"
    ));
    let repeat = r#"{"templates":[{"id":"a","prior":0,"slots":[{"kind":"credits","roles":["writer","writer"]}]}]}"#;
    assert!(names_file(
        refused_with("roles", ("templates/x.json", repeat))?,
        "templates/x.json"
    ));
    let unknown = r#"{"templates":[{"id":"a","prior":0,"slots":[{"kind":"price"}]}]}"#;
    assert!(names_file(
        refused_with("kind", ("templates/x.json", unknown))?,
        "templates/x.json"
    ));
    Ok(())
}

#[test]
fn a_template_id_in_two_files_is_refused_and_every_file_moves_the_hash() -> Result<(), Failure> {
    let root = complete("two")?;
    fs::create_dir_all(root.join("templates"))?;
    let one = r#"{"templates":[{"id":"a","prior":0,"slots":[{"kind":"title"}]}]}"#;
    fs::write(root.join("templates/a.json"), one)?;
    let before = load(&root)?.hash;
    fs::write(root.join("templates/b.json"), one)?;
    assert_eq!(
        load(&root).err(),
        Some(RulesetError::DuplicateTemplate("a".to_owned()))
    );
    fs::remove_file(root.join("templates/b.json"))?;
    fs::write(
        root.join("labels_en.json"),
        LABELS_EN.replace("Others", "Misc"),
    )?;
    assert_ne!(load(&root)?.hash, before);
    Ok(())
}
