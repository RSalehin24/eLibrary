//! The package audit (builder README, "Validation gate" 1 to 3): a package `assemble` wrote
//! passes, and each kind of damage is found by its own check and no other.

mod common;

use common::{Failure, fixture, input};
use domain_builders::{AuditRules, Check, Finding, PackageFile, assemble, audit, page_href};
use domain_structure::{FrontLabels, Navigation};
use domain_text::DisplayText;

const RULES: AuditRules = AuditRules {
    min_chapter_chars: 1,
};

struct Built {
    files: Vec<PackageFile>,
    navigation: Navigation,
}

fn built() -> Result<Built, Failure> {
    let f = fixture();
    let labels = FrontLabels {
        dedication: DisplayText::new("উৎসর্গ"),
        book_info: DisplayText::new("বই বিষয়ক তথ্য"),
    };
    let navigation = Navigation::from_tree(&f.tree, &labels);
    let files = assemble(&input(&f, None, &[]))?;
    Ok(Built { files, navigation })
}

fn findings(built: &Built) -> Vec<Finding> {
    audit(&built.files, &built.navigation, RULES)
}

/// The checks that fired, each once, in order.
fn checks(found: &[Finding]) -> Vec<Check> {
    let mut checks: Vec<Check> = found.iter().map(|f| f.check).collect();
    checks.dedup();
    checks
}

/// Rewrites the text of one file.
fn edit(built: &mut Built, path: &str, change: impl Fn(&str) -> String) -> Result<(), Failure> {
    let file = built
        .files
        .iter_mut()
        .find(|f| f.path == path)
        .ok_or("no such file")?;
    file.bytes = change(std::str::from_utf8(&file.bytes)?).into_bytes();
    Ok(())
}

fn chapter_path(built: &Built, index: usize) -> Result<String, Failure> {
    let item = built.navigation.nav().get(index).ok_or("no entry")?;
    Ok(format!("OEBPS/{}", page_href(item.target)))
}

#[test]
fn a_package_the_builder_wrote_passes() -> Result<(), Failure> {
    let built = built()?;
    assert_eq!(findings(&built), []);
    Ok(())
}

#[test]
fn unsafe_and_repeated_names_are_found() -> Result<(), Failure> {
    let mut built = built()?;
    for path in ["OEBPS/../escape.txt", "OEBPS\\win.txt", "OEBPS/STYLE.css"] {
        built.files.push(PackageFile {
            path: path.to_owned(),
            bytes: Vec::new(),
        });
    }
    let found = findings(&built);
    let named: Vec<&str> = found
        .iter()
        .filter(|f| f.check == Check::Name)
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(
        named,
        ["OEBPS/../escape.txt", "OEBPS\\win.txt", "OEBPS/STYLE.css"]
    );
    Ok(())
}

#[test]
fn a_file_that_is_not_well_formed_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    let path = chapter_path(&built, 0)?;
    edit(&mut built, &path, |text| text.replace("</body>", ""))?;
    let found = findings(&built);
    assert_eq!(checks(&found), [Check::WellFormed]);
    assert_eq!(found.first().map(|f| f.path.as_str()), Some(path.as_str()));
    Ok(())
}

#[test]
fn a_container_that_names_nothing_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    edit(&mut built, "META-INF/container.xml", |t| {
        t.replace("OEBPS/content.opf", "OEBPS/missing.opf")
    })?;
    assert_eq!(checks(&findings(&built)), [Check::Container]);
    Ok(())
}

#[test]
fn manifest_damage_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    built.files.push(PackageFile {
        path: "OEBPS/stray.txt".to_owned(),
        bytes: b"x".to_vec(),
    });
    edit(&mut built, "OEBPS/content.opf", |t| {
        t.replace("id=\"title\"", "id=\"css\"")
    })?;
    let found = findings(&built);
    assert!(
        found
            .iter()
            .all(|f| f.check == Check::Manifest || f.check == Check::Spine)
    );
    let text: Vec<&str> = found.iter().map(|f| f.detail.as_str()).collect();
    assert!(text.iter().any(|d| d.contains("used twice")), "{text:?}");
    assert!(
        text.iter().any(|d| d.contains("not in the manifest")),
        "{text:?}"
    );
    Ok(())
}

#[test]
fn a_manifest_file_that_is_gone_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    let path = chapter_path(&built, 0)?;
    built.files.retain(|f| f.path != path);
    let found = findings(&built);
    assert!(
        found.iter().any(|f| f.check == Check::Manifest),
        "{found:?}"
    );
    Ok(())
}

#[test]
fn a_spine_out_of_order_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    let first = built.navigation.pages().first().ok_or("no page")?;
    let second = built.navigation.pages().get(1).ok_or("no second page")?;
    let (a, b) = (
        format!("idref=\"s-{first}\""),
        format!("idref=\"s-{second}\""),
    );
    edit(&mut built, "OEBPS/content.opf", |t| {
        t.replace(&a, "idref=\"@\"")
            .replace(&b, &a)
            .replace("idref=\"@\"", &b)
    })?;
    assert_eq!(checks(&findings(&built)), [Check::Spine]);
    Ok(())
}

#[test]
fn a_navigation_document_that_differs_from_the_tree_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    let target = built
        .navigation
        .nav()
        .first()
        .map(|i| page_href(i.target))
        .ok_or("no entry")?;
    edit(&mut built, "OEBPS/nav.xhtml", |t| {
        t.replacen(&target, "text/title.xhtml", 1)
    })?;
    assert_eq!(checks(&findings(&built)), [Check::Nav, Check::Ncx]);
    Ok(())
}

#[test]
fn an_ncx_that_differs_from_the_navigation_document_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    let target = built
        .navigation
        .nav()
        .first()
        .map(|i| page_href(i.target))
        .ok_or("no entry")?;
    edit(&mut built, "OEBPS/toc.ncx", |t| {
        t.replacen(&target, "text/title.xhtml", 1)
    })?;
    assert_eq!(checks(&findings(&built)), [Check::Ncx]);
    Ok(())
}

#[test]
fn a_contents_page_that_differs_from_the_tree_is_found() -> Result<(), Failure> {
    let mut built = built()?;
    edit(&mut built, "OEBPS/text/contents.xhtml", |t| {
        t.replacen(".xhtml\"", ".xhtml#x\"", 1)
    })?;
    let found = findings(&built);
    assert!(
        found.iter().any(|f| f.check == Check::Contents),
        "{found:?}"
    );
    Ok(())
}

#[test]
fn references_that_leave_the_package_are_found() -> Result<(), Failure> {
    let mut built = built()?;
    let path = chapter_path(&built, 0)?;
    let links = "<a href=\"https://example.org/\">a</a><a href=\"//host/x\">b</a><a href=\"javascript:run()\">c</a><img src=\"data:image/png;base64,AA\" alt=\"\"/>";
    edit(&mut built, &path, |t| {
        t.replace("</body>", &format!("{links}</body>"))
    })?;
    let found = findings(&built);
    assert_eq!(checks(&found), [Check::External]);
    assert_eq!(found.len(), 4);
    Ok(())
}

#[test]
fn references_that_resolve_to_nothing_are_found() -> Result<(), Failure> {
    let mut built = built()?;
    let path = chapter_path(&built, 0)?;
    let links = "<a href=\"nowhere.xhtml\">a</a><a href=\"#no-such-id\">b</a><a href=\"../style.css#no-id\">c</a><a href=\"\">d</a><a href=\"../../../../x\">e</a>";
    edit(&mut built, &path, |t| {
        t.replace("</body>", &format!("{links}</body>"))
    })?;
    let found = findings(&built);
    assert_eq!(checks(&found), [Check::Link]);
    assert_eq!(
        found.len(),
        4,
        "a fragment into a stylesheet is not checked: {found:?}"
    );
    Ok(())
}

#[test]
fn stylesheet_references_are_checked() -> Result<(), Failure> {
    let mut built = built()?;
    edit(&mut built, "OEBPS/style.css", |t| {
        format!(
            "{t}@font-face{{src:url(\"fonts/gone.ttf\")}}p{{background:url(http://x/y.png)}}@import 'more.css';"
        )
    })?;
    let found = findings(&built);
    let kinds: Vec<Check> = found.iter().map(|f| f.check).collect();
    assert_eq!(
        kinds.iter().filter(|c| **c == Check::Link).count(),
        2,
        "{found:?}"
    );
    assert_eq!(
        kinds.iter().filter(|c| **c == Check::External).count(),
        1,
        "{found:?}"
    );
    Ok(())
}

#[test]
fn a_page_with_nothing_on_it_is_blank() -> Result<(), Failure> {
    let mut built = built()?;
    let blank = chapter_path(&built, 0)?;
    edit(&mut built, &blank, |t| {
        let start = t.find("<body>").map_or(0, |i| i + 6);
        let end = t.find("</body>").unwrap_or(t.len());
        format!("{}{}", &t[..start], &t[end..])
    })?;
    let found = findings(&built);
    assert!(
        found
            .iter()
            .any(|f| f.check == Check::BlankPage && f.path == blank)
    );
    Ok(())
}

#[test]
fn chapters_below_the_configured_text_are_empty_and_zero_turns_it_off() -> Result<(), Failure> {
    let built = built()?;
    let strict = AuditRules {
        min_chapter_chars: 100_000,
    };
    let empty = audit(&built.files, &built.navigation, strict);
    assert!(
        empty
            .iter()
            .filter(|f| f.check == Check::EmptyChapter)
            .count()
            >= 3
    );
    let off = AuditRules {
        min_chapter_chars: 0,
    };
    assert_eq!(audit(&built.files, &built.navigation, off), []);
    Ok(())
}
