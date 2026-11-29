//! The one `Range` form the EPUB stream serves (RFC 9110, section 14): a single `bytes=` range.
//! Anything else is ignored and the whole file is sent, as the RFC allows.

/// What part of a file of a known length a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Span {
    Whole,
    /// Bytes `first..=last`, both inside the file.
    Part {
        first: u64,
        last: u64,
    },
    /// A well-formed range that starts past the end (`416`).
    Unsatisfiable,
}

const UNIT: &str = "bytes=";

/// The span `header` names in a file of `len` bytes.
pub(crate) fn span(header: Option<&str>, len: u64) -> Span {
    let Some(spec) = header.and_then(strip_unit) else {
        return Span::Whole;
    };
    // why: several ranges would need a multipart body; the RFC lets a server send all instead.
    if spec.contains(',') {
        return Span::Whole;
    }
    match spec.trim().split_once('-') {
        Some(("", count)) => suffix(count, len),
        Some((first, "")) => from(first, len),
        Some((first, last)) => between(first, last, len),
        None => Span::Whole,
    }
}

fn strip_unit(header: &str) -> Option<&str> {
    let head = header.get(..UNIT.len())?;
    head.eq_ignore_ascii_case(UNIT)
        .then(|| header.get(UNIT.len()..))
        .flatten()
}

/// Only plain decimal digits; `u64::from_str` would also take a leading `+`.
fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// `bytes=-n`: the last `n` bytes.
fn suffix(count: &str, len: u64) -> Span {
    match (number(count), len.checked_sub(1)) {
        (None, _) => Span::Whole,
        (Some(0), _) | (_, None) => Span::Unsatisfiable,
        (Some(count), Some(last)) => Span::Part {
            first: len.saturating_sub(count),
            last,
        },
    }
}

/// `bytes=a-`: from `a` to the end.
fn from(first: &str, len: u64) -> Span {
    match number(first) {
        None => Span::Whole,
        Some(first) => inside(first, u64::MAX, len),
    }
}

/// `bytes=a-b`; `b` past the end is cut to the end, `b < a` is not a range at all.
fn between(first: &str, last: &str, len: u64) -> Span {
    match (number(first), number(last)) {
        (Some(first), Some(last)) if first <= last => inside(first, last, len),
        _ => Span::Whole,
    }
}

fn inside(first: u64, last: u64, len: u64) -> Span {
    match len.checked_sub(1) {
        Some(end) if first <= end => Span::Part {
            first,
            last: last.min(end),
        },
        _ => Span::Unsatisfiable,
    }
}

#[cfg(test)]
mod tests {
    use super::{Span, span};
    use proptest::prelude::*;

    fn part(first: u64, last: u64) -> Span {
        Span::Part { first, last }
    }

    #[test]
    fn single_ranges_are_served() {
        let cases = [
            ("bytes=0-9", part(0, 9)),
            ("bytes=90-", part(90, 99)),
            ("bytes=-10", part(90, 99)),
            ("bytes=-500", part(0, 99)),
            ("bytes=50-500", part(50, 99)),
            ("BYTES=1-1", part(1, 1)),
        ];
        assert!(
            cases
                .iter()
                .all(|(text, want)| span(Some(text), 100) == *want)
        );
    }

    #[test]
    fn ranges_past_the_end_are_unsatisfiable() {
        let cases = ["bytes=100-", "bytes=100-200", "bytes=-0"];
        assert!(
            cases
                .iter()
                .all(|text| span(Some(text), 100) == Span::Unsatisfiable)
        );
        assert_eq!(span(Some("bytes=-5"), 0), Span::Unsatisfiable);
    }

    #[test]
    fn other_forms_send_the_whole_file() {
        let cases = [
            "bytes=0-1,5-6",
            "bytes=5-1",
            "bytes=+1-2",
            "bytes=x-",
            "bytes=",
            "items=0-1",
            "bytes",
        ];
        assert!(
            cases
                .iter()
                .all(|text| span(Some(text), 100) == Span::Whole)
        );
        assert_eq!(span(None, 100), Span::Whole);
    }

    proptest! {
        #[test]
        fn a_served_part_lies_inside_the_file(header in "bytes=[0-9]{0,4}-[0-9]{0,4}", len in 0_u64..2000) {
            if let Span::Part { first, last } = span(Some(&header), len) {
                prop_assert!(first <= last && last < len);
            }
        }
    }
}
