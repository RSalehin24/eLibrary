//! Ruleset knowledge, pure (planning: rulesets README, "Layout" and "Lexicon correctness"):
//! lexicons are text files with one whole token or phrase per line. A line is checked when the
//! lexicon is parsed (NFC, no zero-width joiners, no duplicates), and an entry matches only whole
//! tokens of the text after `exact_key`, never a substring, so a longer word that contains an
//! entry (প্রথমা against প্রথম) does not match.

mod lexicon;

pub use lexicon::{Lexicon, LexiconIssue, LexiconIssueKind};
