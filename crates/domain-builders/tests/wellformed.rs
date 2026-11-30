//! The XML well-formedness checker of the audit (builder README, "Validation gate" 1; D-132):
//! documents XML 1.0 accepts, one document per kind of refusal with its position, and a
//! property that no text makes it panic.

use domain_builders::{
    MAX_DEPTH, WellFormedReason as Reason, XmlItem, check_well_formed as check, parse_xml,
};
use proptest::prelude::*;

fn refused(text: &str) -> Option<(Reason, usize, usize)> {
    check(text)
        .err()
        .map(|error| (error.reason, error.line, error.column))
}

#[test]
fn documents_xml_accepts_pass() {
    let accepted = [
        "<a/>",
        "<a></a>",
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- c --><a x='1' y=\"2\">t<b/>t</a>\n<!-- end -->",
        "\u{FEFF}<a/>",
        "<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\"><body/></html>",
        "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.1//EN\" \"http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd\"><a/>",
        "<a>&amp;&lt;&gt;&quot;&apos;&#65;&#x41;&#x9;</a>",
        "<a><![CDATA[ <not> & markup ]]></a>",
        "<a><?target some data?></a>",
        "<পুস্তক নাম=\"বই\">লেখা <অধ্যায়/></পুস্তক>",
        "<a:b xmlns:a=\"u\" a:c=\"d\"/>",
        "<a>]]</a><!-- x -->",
        "<a\n  x = \"1\"\n/>",
    ];
    for text in accepted {
        assert_eq!(refused(text), None, "{text}");
    }
}

fn assert_refusals(cases: &[(&str, Reason, usize, usize)]) {
    for (text, reason, line, column) in cases {
        assert_eq!(refused(text), Some((*reason, *line, *column)), "{text:?}");
    }
}

#[test]
fn structure_errors_name_their_reason_and_place() {
    let cases = [
        ("", Reason::RootElement, 1, 1),
        ("text", Reason::RootElement, 1, 1),
        ("<a>", Reason::UnexpectedEnd, 1, 4),
        ("<a></b>", Reason::MismatchedTag, 1, 8),
        ("<a><b></a></b>", Reason::MismatchedTag, 1, 11),
        ("<a/><b/>", Reason::RootElement, 1, 5),
        ("<a/>x", Reason::RootElement, 1, 5),
        ("<a x=1/>", Reason::BadAttributeValue, 1, 6),
        ("<a x=\"<\"/>", Reason::BadAttributeValue, 1, 7),
        ("<a x=\"1\" x=\"2\"/>", Reason::DuplicateAttribute, 1, 11),
        ("<a x=\"1\"y=\"2\"/>", Reason::Unexpected, 1, 9),
        ("<a>&nbsp;</a>", Reason::UndefinedEntity, 1, 5),
        ("<a>&#0;</a>", Reason::BadCharacterReference, 1, 6),
    ];
    assert_refusals(&cases);
}

#[test]
fn text_errors_name_their_reason_and_place() {
    let cases = [
        ("<a>&#xD800;</a>", Reason::BadCharacterReference, 1, 6),
        ("<a>&#x;</a>", Reason::BadCharacterReference, 1, 6),
        ("<a>&amp</a>", Reason::Unexpected, 1, 8),
        ("<a><!-- a -- b --></a>", Reason::BadComment, 1, 16),
        ("<a><!-- a ---></a>", Reason::BadComment, 1, 12),
        ("<a>]]></a>", Reason::CdataEnd, 1, 4),
        (
            "<!DOCTYPE a [<!ENTITY e \"x\">]><a/>",
            Reason::InternalSubset,
            1,
            13,
        ),
        (
            "<a/><?xml version=\"1.0\"?>",
            Reason::MisplacedDeclaration,
            1,
            10,
        ),
        ("<a>\n\u{1}</a>", Reason::BadCharacter, 2, 1),
        ("<1a/>", Reason::ExpectedName, 1, 2),
        ("<a", Reason::UnexpectedEnd, 1, 3),
        ("</a>", Reason::RootElement, 1, 1),
        ("<a>\n<b>\n</a>", Reason::MismatchedTag, 3, 5),
    ];
    assert_refusals(&cases);
}

#[test]
fn nesting_is_bounded() {
    let deep = |n: usize| format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
    assert_eq!(refused(&deep(MAX_DEPTH)), None);
    assert_eq!(
        refused(&deep(MAX_DEPTH + 1)).map(|found| found.0),
        Some(Reason::TooDeep)
    );
}

proptest! {
    /// No text makes the checker panic or loop, and its verdict never depends on anything but
    /// the text (two calls agree).
    #[test]
    fn any_text_gets_a_verdict(text in "\\PC{0,200}") {
        prop_assert_eq!(check(&text), check(&text));
    }

    /// Text and attribute values written with the five escapes are well formed inside an element.
    #[test]
    fn escaped_text_is_well_formed(text in "[a-z<>&\"' \u{0985}-\u{09B9}]{0,60}") {
        let escaped = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;");
        let document = format!("<a v=\"{escaped}\">{escaped}</a>");
        prop_assert_eq!(check(&document), Ok(()));
    }

    /// Cutting a well-formed document short anywhere inside it is never well formed.
    #[test]
    fn a_truncated_document_is_refused(cut in 1_usize..60) {
        let whole = "<a x=\"1\"><b>text &amp; more</b><!-- c --><c/></a>";
        prop_assume!(cut < whole.len());
        prop_assert!(check(&whole[..cut]).is_err());
    }
}

fn start(name: &str, attributes: &[(&str, &str)]) -> XmlItem {
    XmlItem::Start {
        name: name.to_owned(),
        attributes: attributes
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect(),
    }
}

#[test]
fn items_carry_names_attributes_and_text_with_references_resolved() {
    let text = "<?xml version=\"1.0\"?><a href='x?a=1&amp;b=2' n=\"&#x41;\">one &lt; two<b/><![CDATA[<c>]]></a>";
    assert_eq!(
        parse_xml(text),
        Ok(vec![
            start("a", &[("href", "x?a=1&b=2"), ("n", "A")]),
            XmlItem::Text("one < two".to_owned()),
            start("b", &[]),
            XmlItem::End,
            XmlItem::Text("<c>".to_owned()),
            XmlItem::End,
        ])
    );
}

#[test]
fn items_are_not_made_for_a_document_that_is_refused() {
    assert!(parse_xml("<a><b></a>").is_err());
}
