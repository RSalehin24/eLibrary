//! Blocks from a page: content container, chrome, marks, loose text and bounds (block-ir README).

use std::collections::BTreeSet;

use domain_document::{Block, BlockKind, ChromeReason, Mark, Page, PageRef};
use domain_parse::{ExtractRules, extract, parse};

type Failure = Box<dyn std::error::Error>;

fn page_ref() -> PageRef {
    PageRef {
        url_key: "/book".to_owned(),
        sha256: "ab12".to_owned(),
    }
}

fn read(html: &str, rules: &ExtractRules) -> Result<Page, Failure> {
    let dom = parse(html).map_err(|e| format!("{e:?}"))?;
    extract(&dom, &page_ref(), rules).map_err(|e| format!("{e:?}").into())
}

fn rules() -> ExtractRules {
    ExtractRules {
        content_class: Some("entry-content".to_owned()),
        chrome_classes: vec![("share".to_owned(), ChromeReason::Sharing)],
    }
}

fn texts(blocks: &[Block]) -> Vec<&str> {
    blocks.iter().map(|b| b.text.as_str()).collect()
}

#[test]
fn content_blocks_in_order_and_everything_outside_is_recorded_chrome() -> Result<(), Failure> {
    let page = read(
        r#"<nav><p>মেনু</p></nav><div class="entry-content"><h2>অধ্যায়</h2><p>এক</p><hr><blockquote>উক্তি</blockquote></div><footer><p>স্বত্ব</p></footer>"#,
        &rules(),
    )?;
    assert_eq!(texts(&page.blocks), ["অধ্যায়", "এক", "", "উক্তি"]);
    let kinds: Vec<BlockKind> = page.blocks.iter().map(|b| b.kind).collect();
    assert!(matches!(kinds.first(), Some(BlockKind::Heading { level }) if level.get() == 2));
    assert_eq!(kinds.get(2), Some(&BlockKind::Separator));
    assert_eq!(kinds.get(3), Some(&BlockKind::Quote));
    let reasons: Vec<ChromeReason> = page.chrome.iter().map(|c| c.reason).collect();
    assert_eq!(reasons, [ChromeReason::Navigation, ChromeReason::Footer]);
    Ok(())
}

#[test]
fn without_a_content_class_the_body_is_the_content() -> Result<(), Failure> {
    let page = read("<p>এক</p><p>দুই</p>", &ExtractRules::default())?;
    assert_eq!(texts(&page.blocks), ["এক", "দুই"]);
    Ok(())
}

#[test]
fn chrome_classes_inside_the_content_are_chrome() -> Result<(), Failure> {
    let page = read(
        r#"<div class="entry-content"><p>এক</p><div class="share"><p>শেয়ার</p></div></div>"#,
        &rules(),
    )?;
    assert_eq!(texts(&page.blocks), ["এক"]);
    assert_eq!(
        page.chrome.first().map(|c| c.reason),
        Some(ChromeReason::Sharing)
    );
    Ok(())
}

#[test]
fn loose_text_in_a_container_becomes_a_paragraph_in_order() -> Result<(), Failure> {
    let page = read(
        r"<div>শুরু <b>গাঢ়</b> শেষ<p>মাঝ</p>লেজ</div>",
        &ExtractRules::default(),
    )?;
    assert_eq!(texts(&page.blocks), ["শুরু গাঢ় শেষ", "মাঝ", "লেজ"]);
    Ok(())
}

#[test]
fn marks_follow_the_markup_and_the_text() -> Result<(), Failure> {
    let page = read(
        "<p><strong>শিরোনাম</strong></p><p>এক<br>দুই।</p><p><a href=\"https://e.example\">লিংক</a></p><p>A&nbsp;B</p><p>ABC</p>",
        &ExtractRules::default(),
    )?;
    let has = |i: usize, m: Mark| page.blocks.get(i).is_some_and(|b| b.marks.has(m));
    assert!(has(0, Mark::StrongOnly));
    assert!(has(1, Mark::HasBreak) && has(1, Mark::EndsWithDanda) && !has(1, Mark::StrongOnly));
    assert!(has(2, Mark::HasLink));
    assert!(has(3, Mark::HasNbsp));
    assert!(has(4, Mark::AllCaps));
    assert_eq!(texts(&page.blocks).get(3), Some(&"A B"));
    Ok(())
}

#[test]
fn centered_dots_and_empty_paragraphs() -> Result<(), Failure> {
    let page = read(
        "<p>এক</p><p>. . .</p><p>* * *</p><p>  </p><p>দুই</p>",
        &ExtractRules::default(),
    )?;
    let kinds: Vec<BlockKind> = page.blocks.iter().map(|b| b.kind).collect();
    assert_eq!(
        kinds.iter().filter(|k| **k == BlockKind::Separator).count(),
        2
    );
    assert_eq!(
        page.chrome.iter().map(|c| c.reason).collect::<Vec<_>>(),
        [ChromeReason::Empty]
    );
    Ok(())
}

#[test]
fn list_items_know_their_depth_and_images_their_source_scheme() -> Result<(), Failure> {
    let page = read(
        r#"<ul><li>এক</li><li>দুই<ul><li>ভিতর</li></ul></li></ul><img src="https://e.example/a.png" alt="ছবি"><img src="file:///etc/passwd" alt="x">"#,
        &ExtractRules::default(),
    )?;
    let items: Vec<(BlockKind, &str)> = page
        .blocks
        .iter()
        .map(|b| (b.kind, b.text.as_str()))
        .collect();
    assert_eq!(
        items.first(),
        Some(&(BlockKind::ListItem { depth: 0 }, "এক"))
    );
    assert!(items.contains(&(BlockKind::ListItem { depth: 1 }, "ভিতর")));
    assert!(items.contains(&(BlockKind::Image, "ছবি")));
    assert_eq!(
        page.chrome.len(),
        1,
        "the file: image is blocked and recorded"
    );
    Ok(())
}

#[test]
fn scripts_and_markup_attributes_never_reach_a_block() -> Result<(), Failure> {
    let page = read(
        r#"<p onclick="x()">এক<script>alert(1)</script> <a href="javascript:alert(1)" style="x">দুই</a></p>"#,
        &ExtractRules::default(),
    )?;
    let html: Vec<&str> = page.blocks.iter().map(|b| b.html.as_str()).collect();
    assert_eq!(texts(&page.blocks), ["এক দুই"]);
    assert!(
        html.iter()
            .all(|h| !h.contains("script") && !h.contains("onclick") && !h.contains("javascript"))
    );
    Ok(())
}

#[test]
fn ids_are_unique_stable_and_follow_the_origin() -> Result<(), Failure> {
    let html = "<p>এক</p><p>এক</p><div><p>এক</p></div>";
    let first = read(html, &ExtractRules::default())?;
    let again = read(html, &ExtractRules::default())?;
    assert_eq!(first, again);
    let ids: BTreeSet<_> = first.all_ids().collect();
    assert_eq!(
        ids.len(),
        3,
        "equal text at different places has different ids"
    );
    for block in &first.blocks {
        assert_eq!(block.id, block.origin.block_id());
    }
    Ok(())
}
