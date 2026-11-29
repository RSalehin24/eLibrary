//! Organization recognition (entities README, step 6): a publisher value is a name followed by
//! an address; the address starts at the first comma-separated piece that holds a digit or an
//! address word, and runs to the end.

use domain_ruleset::Lexicon;
use domain_text::DisplayText;

/// The lexicons organization recognition reads.
#[derive(Debug, Clone)]
pub struct OrgLexicons {
    /// Words that mark a publisher (প্রকাশনী, পাবলিকেশন্স).
    pub publisher_words: Lexicon,
    /// Words that mark a place line (রোড, বাজার, ঢাকা).
    pub address_words: Lexicon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrgVerdict {
    /// The name holds a publisher word.
    Publisher,
    /// A name with no publisher word; a reviewer should look.
    Doubtful,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Org {
    pub name: DisplayText,
    pub address: Option<DisplayText>,
    pub verdict: OrgVerdict,
}

const COMMAS: [char; 2] = [',', '،'];

fn is_address_piece(piece: &str, lexicons: &OrgLexicons) -> bool {
    piece.chars().any(char::is_numeric) || lexicons.address_words.occurs_in(piece)
}

fn joined(pieces: &[&str]) -> String {
    pieces.join(", ")
}

/// Splits a publisher value into its name and address. `None` when no name is left.
#[must_use]
pub fn assess_org(value: &str, lexicons: &OrgLexicons) -> Option<Org> {
    let pieces: Vec<&str> = value
        .split(COMMAS)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    // The first piece is the name even when it looks like an address word.
    let start = pieces
        .iter()
        .skip(1)
        .position(|piece| is_address_piece(piece, lexicons))
        .map_or(pieces.len(), |at| at + 1);
    let (name, address) = pieces.split_at(start);
    let name = DisplayText::new(&joined(name));
    if name.as_str().is_empty() {
        return None;
    }
    let verdict = if lexicons.publisher_words.occurs_in(name.as_str()) {
        OrgVerdict::Publisher
    } else {
        OrgVerdict::Doubtful
    };
    Some(Org {
        name,
        address: (!address.is_empty()).then(|| DisplayText::new(&joined(address))),
        verdict,
    })
}
