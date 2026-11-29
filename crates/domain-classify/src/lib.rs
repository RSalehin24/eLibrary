//! Block classification, pure (planning: classification README): each block receives exactly one
//! label, chosen by dynamic programming over the sequence under a grammar. This crate holds the
//! decoder; the label set, emission rules and grammar are supplied by the caller.

mod viterbi;

pub use viterbi::{Decoded, Grammar, decode};
