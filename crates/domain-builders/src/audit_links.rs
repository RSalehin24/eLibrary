//! The link and page checks of the audit (builder README, "Validation gate" 3): every reference
//! stays inside the package and resolves, no page is blank, no chapter is empty.

use std::collections::BTreeSet;

use domain_structure::{Navigation, Part};

use crate::audit::{AuditRules, Check, Package, attribute, has_extension, join};
use crate::nav::page_href;
use crate::wellformed::Item;

/// Whether `reference` names a place outside the package: a scheme (`https:`, `data:`,
/// `javascript:`) or a network-path reference (`//host`).
fn is_external(reference: &str) -> bool {
    if reference.starts_with("//") {
        return true;
    }
    let head = reference.split(['/', '?', '#']).next().unwrap_or_default();
    let Some((scheme, _)) = head.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Every `href` and `src` of the XML documents and every `url(...)` of the stylesheets.
pub(crate) fn check_links(package: &mut Package<'_>) {
    let references = collect_references(package);
    for (path, reference) in references {
        check_reference(package, (&path, &reference));
    }
}

fn collect_references(package: &Package<'_>) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for (path, items) in &package.docs {
        found.extend(items.iter().flat_map(|item| item_references(path, item)));
    }
    for (path, file) in &package.files {
        found.extend(stylesheet_references(path, file.bytes.as_slice()));
    }
    found
}

fn item_references(path: &str, item: &Item) -> Vec<(String, String)> {
    let Item::Start { attributes, .. } = item else {
        return Vec::new();
    };
    ["href", "src"]
        .iter()
        .filter_map(|name| attribute(attributes, name))
        .map(|reference| (path.to_owned(), reference.to_owned()))
        .collect()
}

fn stylesheet_references(path: &str, bytes: &[u8]) -> Vec<(String, String)> {
    if !has_extension(path, &["css"]) {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(bytes);
    css_urls(&text).map(|url| (path.to_owned(), url)).collect()
}

/// The `url(...)` and `@import "..."` targets of a stylesheet.
fn css_urls(text: &str) -> impl Iterator<Item = String> + '_ {
    let urls = text
        .split("url(")
        .skip(1)
        .filter_map(|rest| rest.split(')').next());
    let imports = text.split("@import").skip(1).filter_map(|rest| {
        let rest = rest.trim_start();
        rest.starts_with(['"', '\''])
            .then(|| rest.trim_start_matches(['"', '\'']))
            .and_then(|r| r.split(['"', '\'', ';']).next())
    });
    urls.chain(imports)
        .map(|raw| raw.trim().trim_matches(['"', '\'']).to_owned())
}

fn check_reference(package: &mut Package<'_>, (path, reference): (&str, &str)) {
    if reference.is_empty() {
        package.report((Check::Link, path), "an empty reference");
        return;
    }
    if is_external(reference) {
        package.report(
            (Check::External, path),
            format!("`{reference}` leaves the package"),
        );
        return;
    }
    let (file, fragment) = reference.split_once('#').unwrap_or((reference, ""));
    let target = if file.is_empty() {
        Some(path.to_owned())
    } else {
        join(dir_of(path), file)
    };
    let known = target.filter(|t| package.files.contains_key(t.as_str()));
    match known {
        Some(target) => check_fragment(package, (path, reference), (&target, fragment)),
        None => package.report((Check::Link, path), format!("`{reference}` names no file")),
    }
}

fn has_id(item: &Item, fragment: &str) -> bool {
    let Item::Start { attributes, .. } = item else {
        return false;
    };
    attribute(attributes, "id") == Some(fragment)
        || attribute(attributes, "xml:id") == Some(fragment)
}

fn check_fragment(
    package: &mut Package<'_>,
    (path, reference): (&str, &str),
    (target, fragment): (&str, &str),
) {
    if fragment.is_empty() {
        return;
    }
    let found = package
        .docs
        .get(target)
        .map(|items| items.iter().any(|item| has_id(item, fragment)));
    if found == Some(false) {
        package.report((Check::Link, path), format!("`{reference}` names no id"));
    }
}

/// What a page shows: characters of body text outside headings, of headings, and images.
#[derive(Debug, Default, Clone, Copy)]
struct Shown {
    text: usize,
    headings: usize,
    images: usize,
}

fn is_heading(name: &str) -> bool {
    matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

fn measure(items: &[Item]) -> Shown {
    let mut shown = Shown::default();
    let mut stack: Vec<&str> = Vec::new();
    for item in items {
        measure_item(&mut shown, &mut stack, item);
    }
    shown
}

fn measure_item<'a>(shown: &mut Shown, stack: &mut Vec<&'a str>, item: &'a Item) {
    match item {
        Item::Start { name, .. } => {
            stack.push(name);
            shown.images += usize::from(name == "img");
        }
        Item::End => drop(stack.pop()),
        Item::Text(text) => count(shown, stack, text),
    }
}

fn count(shown: &mut Shown, stack: &[&str], text: &str) {
    if !stack.contains(&"body") {
        return;
    }
    let letters = text.chars().filter(|c| !c.is_whitespace()).count();
    if stack.iter().any(|n| is_heading(n)) {
        shown.headings += letters;
    } else {
        shown.text += letters;
    }
}

pub(crate) fn check_pages(
    package: &mut Package<'_>,
    (navigation, rules): (&Navigation, AuditRules),
) {
    let pages: Vec<(String, Shown)> = package
        .docs
        .iter()
        .filter(|(path, _)| has_extension(path, &["xhtml"]) && **path != "OEBPS/nav.xhtml")
        .map(|(path, items)| ((*path).to_owned(), measure(items)))
        .collect();
    let chapters: BTreeSet<String> = navigation
        .nav()
        .iter()
        .filter(|item| item.part != Part::Front)
        .map(|item| format!("OEBPS/{}", page_href(item.target)))
        .collect();
    for (path, shown) in &pages {
        check_page(package, (path, *shown), (&chapters, rules));
    }
}

fn check_page(
    package: &mut Package<'_>,
    (path, shown): (&str, Shown),
    (chapters, rules): (&BTreeSet<String>, AuditRules),
) {
    if shown.text + shown.headings + shown.images == 0 {
        package.report((Check::BlankPage, path), "has no text and no image");
    }
    if chapters.contains(path) && shown.text < rules.min_chapter_chars {
        let detail = format!("{} characters of text", shown.text);
        package.report((Check::EmptyChapter, path), detail);
    }
}
