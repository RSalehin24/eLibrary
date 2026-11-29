//! Entities from the book-information page of a composed book, on synthetic pages.

use std::collections::BTreeMap;

use contracts_ids::BookId;
use domain_classify::{BackLexicons, Hints, Lexicons, Params};
use domain_compose::{
    Composed, EntityRules, LeafState, Manifest, PageEntry, Rules, compose, facts_of,
};
use domain_document::Confidence;
use domain_entities::{
    Field, Labels, Months, NameLexicons, Ordinals, OrgLexicons, OrgVerdict, Role,
};
use domain_parse::ExtractRules;
use domain_ruleset::Lexicon;
use domain_structure::{TocEntry, TocRules, TypeBRules};
use domain_text::DisplayText;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn lex(name: &str, text: &str) -> Result<Lexicon, Failure> {
    Lexicon::parse(name, text).map_err(|e| format!("{e:?}").into())
}

fn entity_rules() -> Result<EntityRules, Failure> {
    Ok(EntityRules {
        labels: Labels::new(vec![
            (Field::Role(Role::Writer), lex("w", "লেখক\n")?),
            (Field::Role(Role::Translator), lex("t", "অনুবাদক\n")?),
            (Field::Publisher, lex("p", "প্রকাশক\n")?),
            (Field::Edition, lex("e", "সংস্করণ\n")?),
            (Field::FirstPublished, lex("f", "প্রথম প্রকাশ\n")?),
            (Field::Original, lex("o", "মূল\n")?),
        ]),
        names: NameLexicons {
            honorifics: lex("h", "ডক্টর\n")?,
            non_person: lex("n", "প্রকাশনী\n")?,
        },
        orgs: OrgLexicons {
            publisher_words: lex("pw", "প্রকাশনী\n")?,
            address_words: lex("aw", "রোড\n")?,
        },
        months: Months::new(vec![(2, lex("feb", "ফেব্রুয়ারি\n")?)]),
        ordinals: Ordinals::new(vec![
            (1, lex("one", "প্রথম\n")?),
            (2, lex("two", "দ্বিতীয়\n")?),
        ]),
    })
}

fn others(i: usize, n: usize) -> DisplayText {
    DisplayText::new(&format!("অন্যান্য {}/{}", i + 1, n))
}

fn rules(unnamed: &dyn Fn(usize, usize) -> DisplayText) -> Result<Rules<'_>, Failure> {
    Ok(Rules {
        type_b: TypeBRules::default(),
        toc: TocRules {
            chapter_prefixes: vec!["/lessons/".to_owned()],
            cross_reference_prefixes: Vec::new(),
        },
        extract: ExtractRules {
            content_class: Some("entry-content".to_owned()),
            chrome_classes: Vec::new(),
        },
        front: Lexicons {
            dedication_markers: lex("d", "উৎসর্গ\n")?,
            info_keys: lex("k", "লেখক\nঅনুবাদক\nপ্রকাশক\nসংস্করণ\nপ্রথম প্রকাশ\nমূল\n")?,
            front_headings: lex("f", "ভূমিকা\n")?,
            chrome_phrases: lex("c", "শেয়ার করুন\n")?,
        },
        back: BackLexicons {
            back_headings: lex("b", "লেখক পরিচিতি\n")?,
            chrome_phrases: lex("c", "শেয়ার করুন\n")?,
        },
        params: Params::default(),
        unnamed_back: unnamed,
        back_confidence: Confidence::new(1.0).ok_or("c")?,
    })
}

fn composed(landing: &str) -> Result<Composed, Failure> {
    let unnamed: &dyn Fn(usize, usize) -> DisplayText = &others;
    let rules = rules(unnamed)?;
    let entry = |p: &str| PageEntry {
        url_key: p.to_owned(),
        sha256: "h".to_owned(),
        state: LeafState::Text,
    };
    let manifest = Manifest {
        book: BookId::from_uuid(Uuid::from_u128(3)),
        landing: entry("/books/b/"),
        toc: vec![TocEntry {
            path: "/lessons/a/".to_owned(),
            title: DisplayText::new("এক"),
            depth: 0,
        }],
        pages: vec![entry("/lessons/a/")],
        hints: Hints::default(),
    };
    let pages: BTreeMap<&str, String> = BTreeMap::from([
        (
            "/books/b/",
            format!("<div class=\"entry-content\">{landing}</div>"),
        ),
        (
            "/lessons/a/",
            "<div class=\"entry-content\"><p>লেখা</p></div>".to_owned(),
        ),
    ]);
    let mut load = |e: &PageEntry| pages.get(e.url_key.as_str()).cloned();
    Ok(compose(&manifest, &rules, &mut load)?)
}

const INFO: &str = "<p>লেখক: রহিম করিম</p><p>অনুবাদক: সালমা বেগম</p>\
<p>প্রকাশক: নীড় প্রকাশনী, ১২ রোড, ঢাকা</p><p>সংস্করণ: দ্বিতীয় সংস্করণ</p>\
<p>প্রথম প্রকাশ: ফেব্রুয়ারি ২০১৫</p><p>মূল: দ্য বুক</p>";

#[test]
fn labelled_lines_give_credits_publisher_edition_date_and_original() -> Result<(), Failure> {
    let done = composed(INFO)?;
    let facts = facts_of(&done, &entity_rules()?);
    assert_eq!(facts.credits.len(), 2);
    let roles: Vec<Role> = facts.credits.iter().map(|c| c.value.role).collect();
    assert_eq!(roles, vec![Role::Writer, Role::Translator]);
    let [publisher] = facts.publishers.as_slice() else {
        return Err("one publisher".into());
    };
    assert_eq!(publisher.value.verdict, OrgVerdict::Publisher);
    assert!(publisher.value.address.is_some());
    assert_eq!(facts.editions.first().and_then(|e| e.value.number), Some(2));
    let date = facts
        .first_published
        .first()
        .map(|d| (d.value.year, d.value.month));
    assert_eq!(date, Some((2015, Some(2))));
    assert_eq!(facts.original_titles.len(), 1);
    assert_eq!(facts.unlabelled.len(), 0);
    Ok(())
}

#[test]
fn every_fact_names_the_block_it_came_from() -> Result<(), Failure> {
    let done = composed(INFO)?;
    let facts = facts_of(&done, &entity_rules()?);
    let all_known = facts
        .credits
        .iter()
        .flat_map(|c| &c.evidence.block_ids)
        .all(|id| done.blocks.contains_key(id));
    assert!(all_known && !facts.credits.is_empty());
    Ok(())
}

#[test]
fn a_line_without_a_known_label_is_listed_not_guessed() -> Result<(), Failure> {
    let done = composed("<p>লেখক: রহিম করিম</p><p>ঢাকা ২০১৫ সালের বই</p>")?;
    let facts = facts_of(&done, &entity_rules()?);
    assert_eq!(facts.credits.len(), 1);
    assert_eq!(facts.publishers.len(), 0);
    Ok(())
}

#[test]
fn a_book_without_a_book_info_page_has_no_facts() -> Result<(), Failure> {
    let done = composed("<p>শুধু একটি অনুচ্ছেদ</p>")?;
    let facts = facts_of(&done, &entity_rules()?);
    assert_eq!(facts.credits.len() + facts.unlabelled.len(), 0);
    Ok(())
}

mod validation {
    use super::{INFO, composed, entity_rules};
    use domain_compose::{ReviewKind, Status, facts_of, validate};

    type Failure = Box<dyn std::error::Error>;

    #[test]
    fn a_book_with_author_title_and_body_is_ready() -> Result<(), Failure> {
        let done = composed(INFO)?;
        let facts = facts_of(&done, &entity_rules()?);
        let verdict = validate(&done, &facts, true);
        assert_eq!(verdict.findings, vec![]);
        assert_eq!(verdict.status, Status::Ready);
        Ok(())
    }

    #[test]
    fn no_author_and_no_title_each_ask_for_review() -> Result<(), Failure> {
        let done = composed("<p>শুধু একটি অনুচ্ছেদ</p>")?;
        let facts = facts_of(&done, &entity_rules()?);
        let verdict = validate(&done, &facts, false);
        let codes: Vec<&str> = verdict.findings.iter().map(|f| f.code).collect();
        assert_eq!(codes, vec!["book.no_title", "entity.no_author"]);
        assert_eq!(verdict.status, Status::NeedsReview);
        assert!(
            verdict
                .findings
                .iter()
                .all(|f| f.review == ReviewKind::LowConfidenceEntity)
        );
        Ok(())
    }
}
