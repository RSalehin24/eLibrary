//! Publisher and address recognition (entities README, step 6).

use domain_entities::{OrgLexicons, OrgVerdict, assess_org};
use domain_ruleset::Lexicon;
use domain_text::DisplayText;

type Failure = Box<dyn std::error::Error>;

fn lexicons() -> Result<OrgLexicons, Failure> {
    let parse = |name, text| Lexicon::parse(name, text).map_err(|e| format!("{e:?}"));
    Ok(OrgLexicons {
        publisher_words: parse("pub", "প্রকাশনী\nপাবলিকেশন্স\n")?,
        address_words: parse("addr", "বাজার\nরোড\nঢাকা\n")?,
    })
}

#[test]
fn a_name_then_an_address_is_split_at_the_first_address_piece() -> Result<(), Failure> {
    let org = assess_org("অনুপম প্রকাশনী, ৩৮/৪ বাংলাবাজার, ঢাকা-১১০০", &lexicons()?).ok_or("none")?;
    assert_eq!(org.name.as_str(), "অনুপম প্রকাশনী");
    assert_eq!(
        org.address.as_ref().map(DisplayText::as_str),
        Some("৩৮/৪ বাংলাবাজার, ঢাকা-১১০০")
    );
    assert_eq!(org.verdict, OrgVerdict::Publisher);
    Ok(())
}

#[test]
fn an_address_word_alone_starts_the_address() -> Result<(), Failure> {
    let org = assess_org("রোদেলা পাবলিকেশন্স, কাটাবন বাজার", &lexicons()?).ok_or("none")?;
    assert_eq!(org.name.as_str(), "রোদেলা পাবলিকেশন্স");
    assert_eq!(
        org.address.as_ref().map(DisplayText::as_str),
        Some("কাটাবন বাজার")
    );
    Ok(())
}

#[test]
fn a_name_alone_and_a_name_without_a_publisher_word() -> Result<(), Failure> {
    let alone = assess_org("সময় প্রকাশনী", &lexicons()?).ok_or("none")?;
    assert_eq!(alone.address, None);
    let doubtful = assess_org("কেউ একজন", &lexicons()?).ok_or("none")?;
    assert_eq!(doubtful.verdict, OrgVerdict::Doubtful);
    // A longer word containing a listed word is not that word.
    let longer = assess_org("ঢাকাই প্রকাশ", &lexicons()?).ok_or("none")?;
    assert_eq!(longer.address, None);
    Ok(())
}

#[test]
fn the_first_piece_is_the_name_whatever_it_looks_like() -> Result<(), Failure> {
    let org = assess_org("ঢাকা প্রকাশনী, ১২ রোড", &lexicons()?).ok_or("none")?;
    assert_eq!(org.name.as_str(), "ঢাকা প্রকাশনী");
    assert_eq!(
        org.address.as_ref().map(DisplayText::as_str),
        Some("১২ রোড")
    );
    assert_eq!(assess_org(" , ", &lexicons()?), None);
    Ok(())
}
