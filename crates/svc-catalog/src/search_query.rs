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

/// One to six ASCII digits.
fn digits(part: &str) -> bool {
    !part.is_empty() && part.len() <= 6 && part.chars().all(|c| c.is_ascii_digit())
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

/// Where a search page resumes: after this rank (six decimals, as text) and book id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cursor {
    rank: String,
    book_id: Uuid,
}

impl Cursor {
    pub(crate) fn encode(&self) -> String {
        format!("s{}~{}", self.rank, self.book_id)
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (rank, id) = text.strip_prefix('s')?.split_once('~')?;
        let (whole, fraction) = rank.split_once('.')?;
        (digits(whole) && digits(fraction)).then_some(())?;
        Some(Self {
            rank: rank.to_owned(),
            book_id: Uuid::parse_str(id).ok()?,
        })
    }
}

pub(crate) struct SearchPage {
    pub(crate) cards: Vec<Card>,
    pub(crate) next: Option<Cursor>,
}

/// The query text; the facet predicate is built from constants, so the string is safe.
fn hits_sql() -> String {
    format!(
        "with hits as (
    select d.book_id, v.slug, d.version_id, v.title, v.summary,
           round((ts_rank_cd(d.doc, e.q) + 0.4 * ts_rank_cd(d.loose_doc, l.q)
                  + case when d.title_exact_key = $3 then 1.0 else 0.0 end)::numeric, 6) as rank
      from search_docs d
      join visible_books v on v.book_id = d.book_id
      cross join (select to_tsquery('simple', $1) as q) e
      cross join (select to_tsquery('simple', $2) as q) l
     where (d.doc @@ e.q or d.loose_doc @@ l.q) and {})
 select book_id, slug, version_id, title, summary, rank::text as rank_text from hits
  where $4::numeric is null or rank < $4::numeric or (rank = $4::numeric and book_id > $5::uuid)
  order by rank desc, book_id asc limit $6",
        predicate(7)
    )
}

/// One page of hits. `limit` is validated by the caller; one extra row tells whether more
/// follow.
///
/// # Errors
/// On a database error.
pub(crate) async fn run(
    pool: &PgPool,
    (query, after, filters): (&Query, Option<&Cursor>, &Filters),
    limit: i64,
) -> Result<SearchPage, sqlx::Error> {
    let sql = sqlx::query(sqlx::AssertSqlSafe(hits_sql()))
        .bind(&query.exact)
        .bind(&query.loose)
        .bind(&query.title_key)
        .bind(after.map(|c| c.rank.as_str()))
        .bind(after.map(|c| c.book_id))
        .bind(limit + 1);
    let rows = bind(sql, filters).fetch_all(pool).await?;
    let keep = usize::try_from(limit).unwrap_or(0);
    let more = rows.len() > keep;
    let kept: Vec<&PgRow> = rows.iter().take(keep).collect();
    let next = match (more, kept.last()) {
        (true, Some(row)) => Some(Cursor {
            rank: row.try_get("rank_text")?,
            book_id: row.try_get("book_id")?,
        }),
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

    #[test]
    fn the_cursor_round_trips_and_refuses_anything_else() {
        let cursor = Cursor {
            rank: "1.250000".to_owned(),
            book_id: Uuid::from_u128(7),
        };
        assert_eq!(Cursor::parse(&cursor.encode()), Some(cursor));
        let id = "00000000-0000-0000-0000-000000000007";
        let bad = [
            String::new(),
            "s".to_owned(),
            "s1~x".to_owned(),
            format!("1.0~{id}"),
            format!("s1.25;drop~{id}"),
            format!("s.5~{id}"),
        ];
        assert!(bad.iter().all(|text| Cursor::parse(text).is_none()));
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
