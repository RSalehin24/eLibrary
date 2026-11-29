//! The reading profile through the public API: allow-list, link rewriting, narrowed attributes,
//! idempotence.

use domain_html::{LinkMap, MAX_SECTION_BYTES, SafeHtml, SanitizeError, sanitize_reading};

/// Chapters become `#section:<name>`; images `#resource:<name>`; the rewritten forms and
/// in-section fragments map to themselves.
struct Map;

impl LinkMap for Map {
    fn rewrite(&self, reference: &str) -> Option<String> {
        map_reference(reference)
    }
}

fn known(name: &str) -> bool {
    matches!(name, "ch1" | "ch2" | "img")
}

fn map_reference(reference: &str) -> Option<String> {
    let own = ["#section:", "#resource:"]
        .iter()
        .find_map(|prefix| reference.strip_prefix(prefix));
    if let Some(name) = own {
        let id = name.split('#').next().unwrap_or(name);
        return known(id).then(|| reference.to_owned());
    }
    if reference.starts_with('#') {
        return Some(reference.to_owned());
    }
    let (path, fragment) = reference.split_once('#').unwrap_or((reference, ""));
    let target = match path {
        "ch2.xhtml" => "#section:ch2",
        "a.png" => "#resource:img",
        _ => return None,
    };
    let suffix = if fragment.is_empty() {
        String::new()
    } else {
        format!("#{fragment}")
    };
    Some(format!("{target}{suffix}"))
}

fn reading(input: &str) -> String {
    sanitize_reading(input, &Map).map_or_else(|e| e.to_string(), SafeHtml::into_string)
}

#[test]
fn keeps_structure_text_and_the_listed_attributes() {
    let input = "<h2 lang=\"bn\" id=\"c1\">অধ্যায়</h2>\
        <p class=\"a b\" style=\"text-align:center\" dir=\"rtl\">আমি <em>বাংলায়</em></p>\
        <table><tr><td colspan=\"2\">x</td></tr></table>";
    assert!(reading(input).contains("<h2 lang=\"bn\" id=\"c1\">অধ্যায়</h2>"));
    assert!(reading(input).contains("<p class=\"a b\" style=\"text-align:center\" dir=\"rtl\">"));
    assert!(reading(input).contains("<td colspan=\"2\">x</td>"));
}

#[test]
fn rewrites_internal_links_and_resources_and_drops_the_rest() {
    let input = "<a href=\"ch2.xhtml#n1\">next</a><a href=\"#n1\">here</a>\
        <a href=\"https://e.example/\">out</a><a href=\"javascript:x()\">js</a>\
        <a href=\"nowhere.xhtml\">gone</a><img src=\"a.png\" alt=\"pic\">\
        <img src=\"data:image/png;base64,AA\" alt=\"inline\"><img src=\"//e.example/p.png\">";
    let out = reading(input);
    assert!(
        out.contains("<a href=\"#section:ch2#n1\">next</a>"),
        "{out}"
    );
    assert!(out.contains("<a href=\"#n1\">here</a>"), "{out}");
    assert!(
        out.contains("<img src=\"#resource:img\" alt=\"pic\">"),
        "{out}"
    );
    assert!(
        !out.contains("e.example") && !out.contains("javascript"),
        "{out}"
    );
    assert!(!out.contains("data:") && !out.contains("nowhere"), "{out}");
}

#[test]
fn narrows_ids_classes_styles_and_spans() {
    let input = "<p id=\"1bad\" class=\"ok bad:x ../x\" style=\"color:red\">a</p>\
        <p id=\"good_id-1\" style=\"color:red;margin-left:1em\" lang=\"x y\">b</p>\
        <table><tr><td colspan=\"99999\" rowspan=\"3\">c</td></tr></table>";
    let out = reading(input);
    assert!(out.contains("<p class=\"ok\">a</p>"), "{out}");
    assert!(
        out.contains("<p id=\"good_id-1\" style=\"margin-left:1em\">b</p>"),
        "{out}"
    );
    assert!(out.contains("<td rowspan=\"3\">c</td>"), "{out}");
}

#[test]
fn removes_scripts_handlers_embeds_and_unknown_wrappers() {
    let input = "<p onclick=\"x()\">t</p><script>alert(1)</script><svg><text>s</text></svg>\
        <iframe src=\"https://e.example\">f</iframe><style>p{}</style>\
        <link rel=\"stylesheet\" href=\"s.css\"><custom-tag>kept</custom-tag><!-- c -->";
    assert_eq!(reading(input), "<p>t</p>kept");
}

#[test]
fn the_size_limit_is_inclusive() {
    let at_limit = "a".repeat(MAX_SECTION_BYTES);
    assert!(sanitize_reading(&at_limit, &Map).is_ok());
    let over = "a".repeat(MAX_SECTION_BYTES + 1);
    assert_eq!(
        sanitize_reading(&over, &Map).err(),
        Some(SanitizeError::TooLarge)
    );
}

use proptest::prelude::*;

fn html_like() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("<p style=\"text-align:Left;color:red\">".to_owned()),
        Just("</p>".to_owned()),
        Just("<script>".to_owned()),
        Just("<a href=\"ch2.xhtml#x\">".to_owned()),
        Just("<a href=\"#section:ch1\">".to_owned()),
        Just("<a href=\"javascript:x\">".to_owned()),
        Just("<img src=\"a.png\" onerror=y alt=z>".to_owned()),
        Just("<div id=\"a1\" class=\"k l\">".to_owned()),
        Just("<svg><p>".to_owned()),
        Just("<!--".to_owned()),
        Just("<td colspan=2>".to_owned()),
        Just("&amp;".to_owned()),
        Just("<".to_owned()),
        "[a-zঅ-হ ।]{0,8}",
    ];
    proptest::collection::vec(piece, 0..40).prop_map(|parts| parts.concat())
}

proptest! {
    #[test]
    fn sanitizing_twice_changes_nothing(input in html_like()) {
        let once = reading(&input);
        prop_assert_eq!(reading(&once), once);
    }

    #[test]
    fn output_has_no_script_handler_or_outside_url(input in html_like()) {
        let out = reading(&input).to_lowercase();
        for bad in ["<script", "<svg", "onerror", "javascript:", "http", "color:"] {
            prop_assert!(!out.contains(bad), "{}", bad);
        }
    }
}
