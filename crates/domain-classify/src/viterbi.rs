//! The decoder: the best label sequence under emission and transition scores, with its margin to
//! the second best (the confidence of the decision). Ties break deterministically: the lower
//! label index wins at every step, so the same input always gives the same sequence.

/// Which transitions are legal and what they cost. Labels are indexes `0..labels`.
pub trait Grammar {
    fn labels(&self) -> usize;
    /// Score for starting a sequence with `label`; `None` when it may not start one.
    fn start(&self, label: usize) -> Option<i64>;
    /// Score for `to` following `from`; `None` when that is illegal.
    fn step(&self, from: usize, to: usize) -> Option<i64>;
    /// Score for ending a sequence after `label`; `None` when it may not end one.
    fn end(&self, label: usize) -> Option<i64>;
}

/// The best sequence and how far ahead of the runner-up it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub path: Vec<usize>,
    pub score: i64,
    /// Best score minus the second best distinct sequence's; `None` when no other legal
    /// sequence exists.
    pub margin: Option<i64>,
}

/// One of the two best ways to reach a label at a position.
#[derive(Debug, Clone, Copy)]
struct Entry {
    score: i64,
    /// The previous label and which of its two entries this one extends.
    from: Option<(usize, usize)>,
}

type Cell = [Option<Entry>; 2];

/// Keeps the better two of the entries offered, by score, earlier offers winning ties.
fn offer(cell: &mut Cell, entry: Entry) {
    let first = cell.first().copied().flatten();
    let second = cell.get(1).copied().flatten();
    let beats = |held: Option<Entry>| held.is_none_or(|h| entry.score > h.score);
    if beats(first) {
        *cell = [Some(entry), first];
    } else if beats(second) {
        *cell = [first, Some(entry)];
    }
}

fn cell_of(entries: impl IntoIterator<Item = Entry>) -> Cell {
    let mut cell: Cell = [None, None];
    for entry in entries {
        offer(&mut cell, entry);
    }
    cell
}

fn first_column(grammar: &impl Grammar, emission: &[i64]) -> Vec<Cell> {
    (0..grammar.labels())
        .map(|label| {
            let score = grammar
                .start(label)
                .zip(emission.get(label))
                .map(|(start, emit)| start + emit);
            cell_of(score.map(|score| Entry { score, from: None }))
        })
        .collect()
}

/// The entries that reaching `to` from the held entries of `from` would give.
fn candidates(
    grammar: &impl Grammar,
    (from, to): (usize, usize),
    (held, emit): (&Cell, Option<i64>),
) -> Vec<Entry> {
    let step = grammar.step(from, to);
    held.iter()
        .enumerate()
        .filter_map(|(rank, entry)| {
            let score = entry
                .zip(step)
                .zip(emit)
                .map(|((e, s), m)| e.score + s + m)?;
            Some(Entry {
                score,
                from: Some((from, rank)),
            })
        })
        .collect()
}

fn next_column(grammar: &impl Grammar, previous: &[Cell], emission: &[i64]) -> Vec<Cell> {
    (0..grammar.labels())
        .map(|to| {
            let emit = emission.get(to).copied();
            let entries = previous
                .iter()
                .enumerate()
                .flat_map(|(from, held)| candidates(grammar, (from, to), (held, emit)));
            cell_of(entries)
        })
        .collect()
}

type End = (i64, usize, usize);

/// Every way to end the sequence: score, last label and which of its entries.
fn endings(grammar: &impl Grammar, last: &[Cell]) -> Vec<End> {
    last.iter()
        .enumerate()
        .flat_map(|(label, cell)| {
            cell.iter()
                .enumerate()
                .filter_map(move |(rank, entry)| Some((label, rank, (*entry)?)))
        })
        .filter_map(|(label, rank, entry)| Some((entry.score + grammar.end(label)?, label, rank)))
        .collect()
}

/// The two best endings: highest score first, ties by lower label, then lower rank.
fn two_best(mut ends: Vec<End>) -> (Option<End>, Option<End>) {
    ends.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    (ends.first().copied(), ends.get(1).copied())
}

/// The label and entry one position earlier, from the entry at `(label, rank)` of `column`.
fn before(column: &[Cell], (label, rank): (usize, usize)) -> Option<(usize, usize)> {
    column.get(label)?.get(rank).copied().flatten()?.from
}

/// Follows the back pointers from the end to the start.
fn trace(columns: &[Vec<Cell>], last: (usize, usize)) -> Vec<usize> {
    let steps = std::iter::successors(
        Some((columns.len().saturating_sub(1), last)),
        |(at, here)| {
            let column = columns.get(*at)?;
            Some((at.checked_sub(1)?, before(column, *here)?))
        },
    );
    let mut path: Vec<usize> = steps.map(|(_, (label, _))| label).collect();
    path.reverse();
    path
}

/// Decodes `emissions` (one row of per-label scores for each position). `None` when no legal
/// sequence exists, and for an empty input.
#[must_use]
pub fn decode(grammar: &impl Grammar, emissions: &[Vec<i64>]) -> Option<Decoded> {
    let (first, rest) = emissions.split_first()?;
    let mut columns = vec![first_column(grammar, first)];
    for emission in rest {
        let previous = columns.last()?;
        let column = next_column(grammar, previous, emission);
        columns.push(column);
    }
    let (best, second) = two_best(endings(grammar, columns.last()?));
    let (score, label, rank) = best?;
    Some(Decoded {
        path: trace(&columns, (label, rank)),
        score,
        margin: second.map(|(other, _, _)| score - other),
    })
}
