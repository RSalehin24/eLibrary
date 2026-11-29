//! Splitting a list of names or labels at its connectors.

/// Words that join two items of a list when they stand alone.
const CONNECTOR_WORDS: [&str; 3] = ["ও", "এবং", "and"];
/// Characters that join two items wherever they stand.
const CONNECTOR_CHARS: [char; 5] = [',', '،', ';', '&', '/'];

fn is_joiner(token: &&str) -> bool {
    let word = CONNECTOR_WORDS.contains(&token.to_lowercase().as_str());
    word || token.chars().all(|c| CONNECTOR_CHARS.contains(&c))
}

fn spaced(c: char) -> String {
    if CONNECTOR_CHARS.contains(&c) {
        return format!(" {c} ");
    }
    c.to_string()
}

/// The items of `text` between connectors (`,` `;` `&` `/` and the whole words ও, এবং, and),
/// each with its words joined by one space; empty items are left out.
#[must_use]
pub fn split_list(text: &str) -> Vec<String> {
    let padded: String = text.chars().map(spaced).collect();
    let tokens: Vec<&str> = padded.split_whitespace().collect();
    tokens
        .split(is_joiner)
        .map(|words| words.join(" "))
        .filter(|item| !item.is_empty())
        .collect()
}
