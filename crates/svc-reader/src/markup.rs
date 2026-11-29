//! The two small scans the section code shares over markup that is not parsed into a tree.

/// The text before the next `<` and the text from it on; `None` when there is no tag left.
pub(crate) fn split_at_tag(text: &str) -> Option<(&str, &str)> {
    text.find('<').and_then(|at| text.split_at_checked(at))
}

/// Index of the `>` that closes the tag, skipping quoted attribute values.
pub(crate) fn tag_end(tail: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    tail.char_indices().find_map(|(index, found)| {
        let closes = found == '>' && quote.is_none();
        quote = next_quote(quote, found);
        closes.then_some(index)
    })
}

fn next_quote(open: Option<char>, found: char) -> Option<char> {
    match open {
        Some(current) if current == found => None,
        Some(_) => open,
        None => matches!(found, '"' | '\'').then_some(found),
    }
}
