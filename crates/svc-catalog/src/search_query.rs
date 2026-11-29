//! The public search query (catalog search design, "Normalization and query"): the query text
//! goes through the same normalizer as the index, every term must match, the last one by
//! prefix. Exact-spelling hits rank first; the loose-key vector adds recall at a lower weight; an
//! equal exact title key gets a boost. Order is total: rank, then book id.

use domain_text::{ExactKey, FuzzyKey};
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

use crate::facets::{Filters, bind, predicate};
use crate::store::{Card, cards_of};

/// Most terms of a query; more are ignored.
const MAX_TERMS: usize = 8;
/// Longest term, in characters.
const MAX_TERM_CHARS: usize = 64;
/// The longest query text a caller may send, in characters (search design: 200).
pub(crate) const MAX_QUERY_CHARS: usize = 200;

/// A query the index can answer: the exact and the loose `tsquery` and the exact title key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    exact: String,
    loose: String,
    title_key: String,
}

fn terms(key: &str) -> Vec<&str> {
    key.split_whitespace()
        .filter(|term| term.chars().count() <= MAX_TERM_CHARS && !term.contains(['\'', '\\']))
        .take(MAX_TERMS)
        .collect()
}

/// `'a' & 'b':*`: every term, the last by prefix.
fn tsquery(key: &str) -> Option<String> {
    let all = terms(key);
    let last = all.len().checked_sub(1)?;
    let parts: Vec<String> = all
        .iter()
        .enumerate()
        .map(|(i, term)| format!("'{term}'{}", if i == last { ":*" } else { "" }))
        .collect();
    Some(parts.join(" & "))
}

impl Query {
    /// `None` when the text has no term (empty, or only punctuation).
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let exact = ExactKey::new(text);
        let loose = FuzzyKey::new(text);
        Some(Self {
            exact: tsquery(exact.as_str())?,
            loose: tsquery(loose.as_str())?,
            title_key: exact.as_str().to_owned(),
        })
    }
}

/// How the hits are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sort {
    /// Rank, best first (needs a query).
    Relevance,
    /// Bengali collation of the title, A to Z.
    Title,
    /// Publication time, newest first.
    Recent,
}

/// Where a page resumes: the sort's own key and the book id. The text names the sort, so a
/// cursor of one order is never read as another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cursor {
    sort: Sort,
    key: String,
    book_id: Uuid,
}

fn all_digits(part: &str, most: usize) -> bool {
    !part.is_empty() && part.len() <= most && part.chars().all(|c| c.is_ascii_digit())
}

/// A rank as `whole.fraction`, six digits each at most.
fn rank_key(key: &str) -> bool {
    key.split_once('.')
        .is_some_and(|(whole, fraction)| all_digits(whole, 6) && all_digits(fraction, 6))
}

/// A collation key in hex: an even number of hex digits, at most 1,024 bytes.
fn hex_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 2_048
        && key.len().is_multiple_of(2)
        && key.chars().all(|c| c.is_ascii_hexdigit())
}

impl Cursor {
    fn tag(&self) -> char {
        match self.sort {
            Sort::Relevance => 's',
            Sort::Title => 't',
            Sort::Recent => 'r',
        }
    }

    pub(crate) fn encode(&self) -> String {
        format!("{}{}~{}", self.tag(), self.key, self.book_id)
    }

    /// The cursor of `sort`, or `None` when the text is not one.
    pub(crate) fn parse(text: &str, sort: Sort) -> Option<Self> {
        let tag = text.chars().next()?;
        let (key, id) = text.get(1..)?.split_once('~')?;
        let (expected, fine) = match sort {
            Sort::Relevance => ('s', rank_key(key)),
            Sort::Title => ('t', hex_key(key)),
            Sort::Recent => ('r', all_digits(key, 18)),
        };
        (tag == expected && fine).then_some(())?;
        Some(Self {
            sort,
            key: key.to_owned(),
            book_id: Uuid::parse_str(id).ok()?,
        })
    }
}

pub(crate) struct SearchPage {
    pub(crate) cards: Vec<Card>,
    pub(crate) next: Option<Cursor>,
}

/// What one page asks for.
pub(crate) struct Spec<'a> {
    pub(crate) query: Option<&'a Query>,
    pub(crate) sort: Sort,
    pub(crate) after: Option<&'a Cursor>,
    pub(crate) filters: &'a Filters,
}

const RANK: &str = "round((ts_rank_cd(d.doc, e.q) + 0.4 * ts_rank_cd(d.loose_doc, l.q)
                  + case when d.title_exact_key = $3 then 1.0 else 0.0 end)::numeric, 6)";

fn after_clause(sort: Sort) -> &'static str {
    match sort {
        Sort::Relevance => {
            "$4::text is null or rank < $4::numeric or (rank = $4::numeric and book_id > $5::uuid)"
        }
        Sort::Title => {
            "$4::text is null or (title_sort, book_id) > (decode($4::text, 'hex'), $5::uuid)"
        }
        Sort::Recent => "$4::text is null or (micros, book_id) < ($4::bigint, $5::uuid)",
    }
}

fn order_by(sort: Sort) -> &'static str {
    match sort {
        Sort::Relevance => "rank desc, book_id asc",
        Sort::Title => "title_sort asc, book_id asc",
        Sort::Recent => "micros desc, book_id desc",
    }
}

/// The query text. Only constants and the facet predicate are put into it, so it is safe; the
/// three text parameters are unused without a query text.
fn hits_sql(spec: &Spec<'_>) -> String {
    let (rank, joins, matched) = if spec.query.is_some() {
        (
            RANK,
            "cross join (select to_tsquery('simple', $1) as q) e
      cross join (select to_tsquery('simple', $2) as q) l",
            "(d.doc @@ e.q or d.loose_doc @@ l.q)",
        )
    } else {
        ("0::numeric", "", "true")
    };
    format!(
        "with hits as (
    select d.book_id, v.slug, d.version_id, v.title, v.summary, d.title_sort,
           (extract(epoch from d.published_at) * 1000000)::bigint as micros,
           {rank} as rank
      from search_docs d
      join visible_books v on v.book_id = d.book_id
      {joins}
     where {matched} and {})
 select book_id, slug, version_id, title, summary, rank::text as rank_text,
        encode(title_sort, 'hex') as sort_hex, micros::text as micros_text from hits
  where {}
  order by {} limit $6",
        predicate(7),
        after_clause(spec.sort),
        order_by(spec.sort)
    )
}

fn next_cursor(sort: Sort, row: &PgRow) -> Result<Cursor, sqlx::Error> {
    let column = match sort {
        Sort::Relevance => "rank_text",
        Sort::Title => "sort_hex",
        Sort::Recent => "micros_text",
    };
    Ok(Cursor {
        sort,
        key: row.try_get(column)?,
        book_id: row.try_get("book_id")?,
    })
}

/// One page of hits. `limit` is validated by the caller; one extra row tells whether more
/// follow.
///
/// # Errors
/// On a database error.
pub(crate) async fn run(
    pool: &PgPool,
    spec: &Spec<'_>,
    limit: i64,
) -> Result<SearchPage, sqlx::Error> {
    let sql = sqlx::query(sqlx::AssertSqlSafe(hits_sql(spec)))
        .bind(spec.query.map(|q| q.exact.as_str()))
        .bind(spec.query.map(|q| q.loose.as_str()))
        .bind(spec.query.map(|q| q.title_key.as_str()))
        .bind(spec.after.map(|c| c.key.as_str()))
        .bind(spec.after.map(|c| c.book_id))
        .bind(limit + 1);
    let rows = bind(sql, spec.filters).fetch_all(pool).await?;
    let keep = usize::try_from(limit).unwrap_or(0);
    let more = rows.len() > keep;
    let kept: Vec<&PgRow> = rows.iter().take(keep).collect();
    let next = match (more, kept.last()) {
        (true, Some(row)) => Some(next_cursor(spec.sort, row)?),
        _ => None,
    };
    Ok(SearchPage {
        cards: cards_of(pool, &kept).await?,
        next,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_term_is_a_prefix_and_every_term_must_match() {
        let query = Query::parse("Pather Panch");
        assert_eq!(
            query.map(|q| q.exact),
            Some("'pather' & 'panch':*".to_owned())
        );
    }

    #[test]
    fn punctuation_only_is_no_query() {
        assert_eq!(Query::parse("  ?!  "), None);
        assert_eq!(Query::parse(""), None);
    }

    #[test]
    fn quotes_and_operators_cannot_reach_the_tsquery() {
        let query = Query::parse("a' | b & !c:* \\d");
        let text = query.map_or_default(|q| q.exact);
        assert!(
            !text.contains('|') && !text.contains('!') && !text.contains('\\'),
            "{text}"
        );
        assert!(text.matches('\'').count().is_multiple_of(2), "{text}");
    }

    const SORTS: [Sort; 3] = [Sort::Relevance, Sort::Title, Sort::Recent];

    fn round_trips(sort: Sort, key: &str) -> bool {
        let cursor = Cursor {
            sort,
            key: key.to_owned(),
            book_id: Uuid::from_u128(7),
        };
        let text = cursor.encode();
        let others = SORTS.iter().filter(|other| **other != sort);
        Cursor::parse(&text, sort) == Some(cursor)
            && others
                .into_iter()
                .all(|other| Cursor::parse(&text, *other).is_none())
    }

    #[test]
    fn a_cursor_round_trips_in_its_own_sort_only() {
        assert!(round_trips(Sort::Relevance, "1.250000"));
        assert!(round_trips(Sort::Title, "00ff10"));
        assert!(round_trips(Sort::Recent, "1800000000000000"));
    }

    #[test]
    fn a_cursor_refuses_anything_else() {
        let id = "00000000-0000-0000-0000-000000000007";
        let bad = [
            (String::new(), Sort::Relevance),
            ("s".to_owned(), Sort::Relevance),
            ("s1~x".to_owned(), Sort::Relevance),
            (format!("1.0~{id}"), Sort::Relevance),
            (format!("s1.25;drop~{id}"), Sort::Relevance),
            (format!("s.5~{id}"), Sort::Relevance),
            (format!("tzz~{id}"), Sort::Title),
            (format!("t0~{id}"), Sort::Title),
            (format!("r-5~{id}"), Sort::Recent),
        ];
        assert!(
            bad.iter()
                .all(|(text, sort)| Cursor::parse(text, *sort).is_none())
        );
    }

    #[test]
    fn a_term_is_bounded_and_so_is_the_term_count() {
        let long = "a".repeat(MAX_TERM_CHARS + 1);
        assert_eq!(terms(&long).len(), 0);
        let many = (0..20)
            .map(|n| format!("w{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(terms(&many).len(), MAX_TERMS);
    }
}
