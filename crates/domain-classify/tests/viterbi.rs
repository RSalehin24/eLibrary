//! The decoder against exhaustive search on small random grammars: the best score, the margin
//! to the second best sequence and the legality of the path.

use domain_classify::{Grammar, decode};
use proptest::prelude::*;

const LABELS: usize = 3;

#[derive(Debug, Clone)]
struct Table {
    start: [Option<i64>; LABELS],
    end: [Option<i64>; LABELS],
    step: [[Option<i64>; LABELS]; LABELS],
}

impl Grammar for Table {
    fn labels(&self) -> usize {
        LABELS
    }
    fn start(&self, label: usize) -> Option<i64> {
        self.start.get(label).copied().flatten()
    }
    fn step(&self, from: usize, to: usize) -> Option<i64> {
        self.step.get(from)?.get(to).copied().flatten()
    }
    fn end(&self, label: usize) -> Option<i64> {
        self.end.get(label).copied().flatten()
    }
}

/// The score of a whole sequence, `None` when it is illegal.
fn score(table: &Table, emissions: &[Vec<i64>], path: &[usize]) -> Option<i64> {
    let first = *path.first()?;
    let last = *path.last()?;
    let mut total = table.start(first)? + emissions.first()?.get(first)?;
    for (at, pair) in path.windows(2).enumerate() {
        let (from, to) = (*pair.first()?, *pair.get(1)?);
        total += table.step(from, to)? + emissions.get(at + 1)?.get(to)?;
    }
    Some(total + table.end(last)?)
}

fn extended(path: &[usize], label: usize) -> Vec<usize> {
    let mut next = path.to_vec();
    next.push(label);
    next
}

fn all_paths(length: usize) -> Vec<Vec<usize>> {
    (0..length).fold(vec![Vec::new()], |paths, _| {
        paths
            .iter()
            .flat_map(|p| (0..LABELS).map(|l| extended(p, l)))
            .collect()
    })
}

fn option_score() -> impl Strategy<Value = Option<i64>> {
    prop_oneof![1 => Just(None), 3 => (-5_i64..=5).prop_map(Some)]
}

fn table() -> impl Strategy<Value = Table> {
    (
        proptest::array::uniform3(option_score()),
        proptest::array::uniform3(option_score()),
        proptest::array::uniform3(proptest::array::uniform3(option_score())),
    )
        .prop_map(|(start, end, step)| Table { start, end, step })
}

proptest! {
    #[test]
    fn matches_exhaustive_search(
        table in table(),
        emissions in proptest::collection::vec(proptest::collection::vec(-5_i64..=5, LABELS), 1..6),
    ) {
        let mut scores: Vec<i64> = all_paths(emissions.len())
            .iter()
            .filter_map(|p| score(&table, &emissions, p))
            .collect();
        scores.sort_unstable_by(|a, b| b.cmp(a));
        match decode(&table, &emissions) {
            None => prop_assert!(scores.is_empty()),
            Some(decoded) => {
                prop_assert_eq!(Some(decoded.score), scores.first().copied());
                prop_assert_eq!(decoded.margin, scores.get(1).map(|second| decoded.score - second));
                prop_assert_eq!(score(&table, &emissions, &decoded.path), Some(decoded.score));
                prop_assert_eq!(decode(&table, &emissions), Some(decoded));
            }
        }
    }
}

#[test]
fn empty_input_has_no_decoding() {
    let table = Table {
        start: [Some(0); LABELS],
        end: [Some(0); LABELS],
        step: [[Some(0); LABELS]; LABELS],
    };
    assert_eq!(decode(&table, &[]), None);
}
