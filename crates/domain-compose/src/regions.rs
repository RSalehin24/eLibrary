//! Front and back of the landing page. The landing page's content blocks are the front matter;
//! when the adapter marks the contents list as navigation chrome inside the content, the blocks
//! after it are the back matter.

use domain_document::{Block, ChromeBlock, ChromeReason};

/// Splits the landing page's blocks into (front, back).
///
/// The marker is the first navigation chrome block that comes after the first content block:
/// furniture before the content (a site header) and after all of it (a footer) is not a
/// contents list and moves nothing. Content blocks after the marker are the back region.
pub fn split(blocks: &[Block], chrome: &[ChromeBlock]) -> (Vec<Block>, Vec<Block>) {
    let first = blocks.iter().map(|b| b.origin.ordinal).min();
    let marker = first.and_then(|first| {
        chrome
            .iter()
            .filter(|c| c.reason == ChromeReason::Navigation)
            .map(|c| c.origin.ordinal)
            .filter(|ordinal| *ordinal > first)
            .min()
    });
    match marker {
        Some(at) => blocks.iter().cloned().partition(|b| b.origin.ordinal < at),
        None => (blocks.to_vec(), Vec::new()),
    }
}
