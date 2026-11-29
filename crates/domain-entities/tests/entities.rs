//! Info-line labels, people and dates (entities README, steps 2, 4, 5 and 7).

use domain_entities::{
    Field, Labels, Months, NameLexicons, Role, Verdict, assess, credits, parse_date,
    parse_info_line, split_list,
};
use domain_ruleset::Lexicon;
use domain_text::DisplayText;
use proptest::prelude::*;

type Failure = Box<dyn std::error::Error>;

fn lexicon(name: &str, text: &str) -> Result<Lexicon, Failure> {
    Lexicon::parse(name, text).map_err(|e| format!("{e:?}").into())
}

fn labels() -> Result<Labels, Failure> {
    Ok(Labels::new(vec![
        (
            Field::Role(Role::Writer),
            lexicon("w", "লেখক\nরচনা\nলিখিত\n")?,
        ),
        (
            Field::Role(Role::Translator),
            lexicon("t", "অনুবাদক\nঅনুবাদ\nভাষান্তর\n")?,
        ),
        (Field::Role(Role::Editor), lexicon("e", "সম্পাদক\nসম্পাদনা\n")?),
        (Field::Publisher, lexicon("p", "প্রকাশক\nপ্রকাশনী\n")?),
        (Field::FirstPublished, lexicon("f", "প্রথম প্রকাশ\n")?),
        (Field::Edition, lexicon("s", "সংস্করণ\n")?),
        (Field::Original, lexicon("o", "মূল\n")?),
    ]))
}

fn names() -> Result<NameLexicons, Failure> {
    Ok(NameLexicons {
        honorifics: lexicon("h", "ডক্টর\nড.\nঅধ্যাপক\nসৈয়দ\n")?,
        non_person: lexicon("n", "ঢাকা\nজানুয়ারি\nপ্রকাশনী\nঅনুবাদ\n")?,
    })
}

fn months() -> Result<Months, Failure> {
    Ok(Months::new(vec![
        (1, lexicon("jan", "জানুয়ারি\nজানুয়ারী\n")?),
        (2, lexicon("feb", "ফেব্রুয়ারি\nফেব্রুয়ারী\n")?),
    ]))
}

#[test]
fn a_line_names_its_field_and_keeps_its_value() -> Result<(), Failure> {
    let line = parse_info_line("লেখক: কেউ একজন", &labels()?).ok_or("no line")?;
    assert_eq!(line.fields, [Field::Role(Role::Writer)]);
    assert_eq!(line.value.as_str(), "কেউ একজন");
    let first = parse_info_line("প্রথম প্রকাশ – ফেব্রুয়ারি ২০১২", &labels()?).ok_or("none")?;
    assert_eq!(first.fields, [Field::FirstPublished]);
    Ok(())
}

#[test]
fn compound_roles_give_several_fields_once_each() -> Result<(), Failure> {
    let line = parse_info_line("অনুবাদ ও সম্পাদনা – ফারুক হোসেন", &labels()?).ok_or("none")?;
    assert_eq!(
        line.fields,
        [Field::Role(Role::Translator), Field::Role(Role::Editor)]
    );
    let twice = parse_info_line("লেখক, রচনা: কেউ", &labels()?).ok_or("none")?;
    assert_eq!(twice.fields, [Field::Role(Role::Writer)]);
    Ok(())
}

#[test]
fn a_label_must_be_whole_and_known() -> Result<(), Failure> {
    let labels = labels()?;
    // A longer word that contains a label is not that label.
    assert_eq!(parse_info_line("লেখকগণ: অনেকে", &labels), None);
    // One unknown piece spoils the label; no separator and no value are not lines.
    assert_eq!(parse_info_line("লেখক ও কেউ: নাম", &labels), None);
    assert_eq!(parse_info_line("লেখক কেউ", &labels), None);
    assert_eq!(parse_info_line("লেখক:   ", &labels), None);
    Ok(())
}

#[test]
fn lists_split_at_connectors_only() {
    assert_eq!(
        split_list("আলি, বেগম ও রহিম এবং করিম & সেলিম / জন and মেরি"),
        ["আলি", "বেগম", "রহিম", "করিম", "সেলিম", "জন", "মেরি"]
    );
    // "ও" inside a word does not split; empty items are dropped.
    assert_eq!(split_list("ওয়াসি, , আলী"), ["ওয়াসি", "আলী"]);
}

#[test]
fn names_are_scored_by_features_not_vetoes() -> Result<(), Failure> {
    let lexicons = names()?;
    let usual = assess("ফারুক হোসেন", &lexicons);
    assert_eq!(usual.verdict, Verdict::Person);
    assert_eq!(usual.rules, ["name.token_count", "name.shape"]);
    assert_eq!(assess("জে. কে. রাউলিং", &lexicons).verdict, Verdict::Person);
    let titled = assess("ডক্টর সৈয়দ আলী", &lexicons);
    assert_eq!(
        titled.honorific.as_ref().map(DisplayText::as_str),
        Some("ডক্টর সৈয়দ")
    );
    assert_eq!(titled.name.as_str(), "আলী");
    assert_eq!(titled.verdict, Verdict::Person);
    for text in ["এই বইটি লেখার কারণ অনেক", "ঢাকা", "২০১২", "তিনি আসেন।", ""]
    {
        assert_eq!(
            assess(text, &lexicons).verdict,
            Verdict::NotPerson,
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn a_longer_word_holding_a_non_person_word_is_not_blocked() -> Result<(), Failure> {
    // ঢাকা is listed; ঢাকাই is a different word.
    assert_eq!(assess("ঢাকাই কুট্টি", &names()?).verdict, Verdict::Person);
    Ok(())
}

#[test]
fn credits_pair_each_person_with_each_role() -> Result<(), Failure> {
    let line =
        parse_info_line("অনুবাদ ও সম্পাদনা – ফারুক হোসেন ও রহিম উদ্দিন", &labels()?).ok_or("none")?;
    let found = credits(&line, &names()?);
    let pairs: Vec<(Role, &str)> = found
        .iter()
        .map(|c| (c.role, c.person.name.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            (Role::Translator, "ফারুক হোসেন"),
            (Role::Translator, "রহিম উদ্দিন"),
            (Role::Editor, "ফারুক হোসেন"),
            (Role::Editor, "রহিম উদ্দিন"),
        ]
    );
    let publisher = parse_info_line("প্রকাশক: অন্য প্রকাশনী", &labels()?).ok_or("none")?;
    assert_eq!(credits(&publisher, &names()?), []);
    Ok(())
}

#[test]
fn dates_are_a_year_with_an_optional_month() -> Result<(), Failure> {
    let months = months()?;
    let date = |t: &str| parse_date(t, &months).map(|d| (d.year, d.month));
    assert_eq!(date("ফেব্রুয়ারি ২০১২"), Some((2012, Some(2))));
    assert_eq!(date("জানুয়ারী, 2020"), Some((2020, Some(1))));
    assert_eq!(date("২০১২"), Some((2012, None)));
    // A Bengali-calendar year, an unknown month, extra words and a bare month stay text.
    assert_eq!(date("১৪২৫"), None);
    assert_eq!(date("মার্চ ২০১২"), None);
    assert_eq!(date("প্রথম ফেব্রুয়ারি ২০১২"), None);
    assert_eq!(date("ফেব্রুয়ারি"), None);
    assert_eq!(date(""), None);
    Ok(())
}

proptest! {
    /// Splitting never loses a word and never leaves an empty item.
    #[test]
    fn split_keeps_every_word(text in "[ক-হা-ৌ ,;&/]{0,40}") {
        let items = split_list(&text);
        prop_assert!(items.iter().all(|i| !i.is_empty()));
        let words = |s: &str| s.split(|c: char| c.is_whitespace() || ",;&/".contains(c)).filter(|w| !w.is_empty()).count();
        let joined = items.join(" ");
        prop_assert_eq!(words(&joined), words(&text));
    }
}

#[test]
fn edition_numbers_come_from_whole_ordinal_words_or_small_numbers() -> Result<(), Failure> {
    use domain_entities::{Ordinals, edition_number};
    let ordinals = Ordinals::new(vec![
        (1, lexicon("one", "প্রথম\n")?),
        (2, lexicon("two", "দ্বিতীয়\n")?),
    ]);
    assert_eq!(edition_number("প্রথম সংস্করণ", &ordinals), Some(1));
    assert_eq!(edition_number("দ্বিতীয় মুদ্রণ ২০১৫", &ordinals), Some(2));
    assert_eq!(edition_number("সংস্করণ ৩", &ordinals), Some(3));
    // A longer word, a year and no number at all give none.
    assert_eq!(edition_number("প্রথমা সংস্করণ", &ordinals), None);
    assert_eq!(edition_number("২০১৫", &ordinals), None);
    assert_eq!(edition_number("পরিমার্জিত সংস্করণ", &ordinals), None);
    Ok(())
}
