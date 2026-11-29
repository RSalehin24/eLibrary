//! Series, positional templates, evidence (entities README, steps 3 and section 2).

use domain_document::BlockId;
use domain_entities::{
    Choice, NameLexicons, Role, Slot, Source, Template, TemplateSet, credits, found_credits,
    parse_info_line, parse_series, person_confidence, ratio_confidence,
};
use domain_entities::{Field, Labels};
use domain_ruleset::Lexicon;
use proptest::prelude::*;

type Failure = Box<dyn std::error::Error>;

fn lexicon(name: &str, text: &str) -> Result<Lexicon, Failure> {
    Lexicon::parse(name, text).map_err(|e| format!("{e:?}").into())
}

fn set<'a>(templates: &'a [Template], lexicons: &'a NameLexicons, margin: i32) -> TemplateSet<'a> {
    TemplateSet {
        templates,
        lexicons,
        min_margin: margin,
    }
}

fn names() -> Result<NameLexicons, Failure> {
    Ok(NameLexicons {
        honorifics: lexicon("h", "ডক্টর\nসৈয়দ\n")?,
        non_person: lexicon("n", "সমগ্র\nরচনাবলী\nউপন্যাস\nসিরিজ\n")?,
    })
}

fn templates() -> Vec<Template> {
    let credits = |roles: Vec<Role>| Slot::Credits(roles);
    vec![
        Template {
            id: "title-series-author".into(),
            slots: vec![Slot::Title, Slot::Series, credits(vec![Role::Writer])],
            prior: 1,
        },
        Template {
            id: "title-author-series".into(),
            slots: vec![Slot::Title, credits(vec![Role::Writer]), Slot::Series],
            prior: 1,
        },
        Template {
            id: "title-series-author-translator-editor".into(),
            slots: vec![
                Slot::Title,
                Slot::Series,
                credits(vec![Role::Writer]),
                credits(vec![Role::Translator, Role::Editor]),
            ],
            prior: 0,
        },
    ]
}

#[test]
fn a_volume_word_and_number_at_the_end_are_the_volume() -> Result<(), Failure> {
    let words = lexicon("v", "খণ্ড\nভাগ\n")?;
    let series = parse_series("রচনাসমগ্র, খণ্ড ১০", &words).ok_or("none")?;
    assert_eq!(series.name.as_str(), "রচনাসমগ্র");
    assert_eq!(series.volume, Some(10));
    let bengali = parse_series("সিরিজ (ভাগ ৩)", &words).ok_or("none")?;
    assert_eq!(bengali.name.as_str(), "সিরিজ");
    assert_eq!(bengali.volume, Some(3));
    Ok(())
}

#[test]
fn a_series_without_a_volume_keeps_its_whole_text() -> Result<(), Failure> {
    let words = lexicon("v", "খণ্ড\n")?;
    let plain = parse_series("তিন গোয়েন্দা", &words).ok_or("none")?;
    assert_eq!((plain.name.as_str(), plain.volume), ("তিন গোয়েন্দা", None));
    // A longer word that contains the volume word is not the volume word.
    let longer = parse_series("খণ্ডিত ১", &words).ok_or("none")?;
    assert_eq!((longer.name.as_str(), longer.volume), ("খণ্ডিত ১", None));
    // A volume with no name is no series.
    assert!(parse_series("খণ্ড ১", &words).is_none());
    // A year is not a volume.
    let year = parse_series("সমগ্র খণ্ড ২০১৫", &words).ok_or("none")?;
    assert_eq!(year.volume, None);
    Ok(())
}

#[test]
fn four_lines_choose_the_four_slot_template() -> Result<(), Failure> {
    let lines = [
        "পথের পাঁচালী",
        "বিভূতিভূষণ উপন্যাস সিরিজ",
        "বিভূতিভূষণ বন্দ্যোপাধ্যায়",
        "রহিম করিম ও সৈয়দ আলী",
    ];
    let Choice::Chosen(matched) = set(&templates(), &names()?, 2).choose(&lines) else {
        return Err("not chosen".into());
    };
    assert_eq!(matched.template, "title-series-author-translator-editor");
    assert_eq!(matched.margin, None);
    let last = matched.assigned.last().ok_or("no slot")?;
    // Two people, two roles each.
    assert_eq!(last.credits.len(), 4);
    assert!(last.credits.iter().any(|c| c.role == Role::Editor));
    Ok(())
}

#[test]
fn the_slot_order_follows_where_the_name_stands() -> Result<(), Failure> {
    let lines = ["পথের পাঁচালী", "রচনাবলী সমগ্র", "বিভূতিভূষণ বন্দ্যোপাধ্যায়"];
    let Choice::Chosen(matched) = set(&templates(), &names()?, 2).choose(&lines) else {
        return Err("not chosen".into());
    };
    assert_eq!(matched.template, "title-series-author");
    assert!(matched.margin.is_some_and(|m| m >= 2));
    Ok(())
}

#[test]
fn an_even_fit_is_ambiguous_and_never_broken_by_order() -> Result<(), Failure> {
    // Two unlabelled name-like lines after a title: either could be the writer or the series.
    let lines = ["পথের পাঁচালী", "রহিম করিম", "সুমন আলী"];
    let outcome = set(&templates(), &names()?, 3).choose(&lines);
    let Choice::Ambiguous { templates } = outcome else {
        return Err(format!("{outcome:?}").into());
    };
    assert_eq!(templates.len(), 2);
    Ok(())
}

#[test]
fn no_template_of_that_size_or_a_blank_line_gives_no_template() -> Result<(), Failure> {
    let two = ["এক", "দুই"];
    assert_eq!(
        set(&templates(), &names()?, 2).choose(&two),
        Choice::NoTemplate
    );
    let blank = ["এক", " ", "তিন"];
    assert_eq!(
        set(&templates(), &names()?, 2).choose(&blank),
        Choice::NoTemplate
    );
    Ok(())
}

#[test]
fn credits_carry_the_blocks_and_a_confidence_from_the_name_score() -> Result<(), Failure> {
    let labels = Labels::new(vec![(Field::Role(Role::Writer), lexicon("w", "লেখক\n")?)]);
    let line = parse_info_line("লেখক: সৈয়দ রহিম করিম", &labels).ok_or("no line")?;
    let people = credits(&line, &names()?);
    let block = BlockId::derive("aa", "/html/body/p[1]", 0);
    let found = found_credits(
        people,
        Source {
            blocks: &[block],
            rule_id: "kv.role_label",
        },
    );
    let first = found.first().ok_or("none")?;
    assert_eq!(first.evidence.block_ids, vec![block]);
    assert_eq!(first.evidence.rule_id, "kv.role_label");
    assert_eq!(
        first.evidence.confidence,
        person_confidence(&first.value.person)
    );
    assert!((first.evidence.confidence.get() - 1.0).abs() < 1e-9);
    Ok(())
}

#[test]
fn a_ratio_is_clamped_and_a_non_positive_whole_gives_none() {
    assert!((ratio_confidence(9, 5).get() - 1.0).abs() < 1e-9);
    assert!(ratio_confidence(-3, 5).get().abs() < 1e-9);
    assert!(ratio_confidence(3, 0).get().abs() < 1e-9);
}

proptest! {
    #[test]
    fn the_choice_does_not_depend_on_the_order_of_the_templates(
        lines in proptest::collection::vec("[\u{0985}-\u{09B9} ]{1,12}", 3..=4),
        margin in 0i32..5,
    ) {
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let lexicons = names().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let forward = set(&templates(), &lexicons, margin).choose(&refs);
        let mut reversed = templates();
        reversed.reverse();
        let backward = set(&reversed, &lexicons, margin).choose(&refs);
        let same = |a: &Choice, b: &Choice| match (a, b) {
            (Choice::Chosen(x), Choice::Chosen(y)) => x == y,
            (Choice::Ambiguous { templates: x }, Choice::Ambiguous { templates: y }) => x == y,
            (Choice::NoTemplate, Choice::NoTemplate) => true,
            _ => false,
        };
        prop_assert!(same(&forward, &backward));
    }
}
