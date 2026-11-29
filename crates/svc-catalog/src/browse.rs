//! The facet index (`GET /api/catalog/browse/{facet}`) and the books of one facet value
//! (`/browse/{facet}/{id}`, the same answer as `/books` with that filter): writers, translators,
//! editors, compilers, publishers, series and categories, with how many visible books each has.
//! Counts come from the same `search_docs` arrays the filters use, so a count equals the size of
//! the filtered list. Names order by their bytes (`"C"` collation) and then id; the Bengali
//! alphabet order for names is not built.

use axum::extract::{Path, RawQuery, State};
use axum::response::Response;
use contracts_http::Page;
use serde::Serialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::http::{AppState, parse_limit, respond};
use crate::reply::{Failure, public_json};

/// The facets that have an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Facet {
    Writers,
    Translators,
    Editors,
    Compilers,
    Publishers,
    Series,
    Categories,
}

/// `select` of one facet's values with their counts, in the order of the keyset.
macro_rules! index_sql {
    ($array:literal, $table:literal, $name:literal) => {
        concat!(
            "select t.id, t.", $name, " as name, count(*)::bigint as books,
                    encode(convert_to(t.", $name, ", 'UTF8'), 'hex') as name_hex
               from search_docs d cross join lateral unnest(d.", $array, ") as u(id)
               join ", $table, " t on t.id = u.id
              where $1::text is null
                 or (t.", $name, " collate \"C\", t.id) > (convert_from(decode($1::text, 'hex'), 'UTF8') collate \"C\", $2::uuid)
              group by t.id, t.", $name, "
              order by t.", $name, " collate \"C\", t.id limit $3"
        )
    };
}

impl Facet {
    pub(crate) fn parse(path: &str) -> Option<Self> {
        match path {
            "writers" => Some(Self::Writers),
            "translators" => Some(Self::Translators),
            "editors" => Some(Self::Editors),
            "compilers" => Some(Self::Compilers),
            "publishers" => Some(Self::Publishers),
            "series" => Some(Self::Series),
            "categories" => Some(Self::Categories),
            _ => None,
        }
    }

    /// The list parameter that filters by this facet.
    pub(crate) fn param(self) -> &'static str {
        match self {
            Self::Writers => "writer",
            Self::Translators => "translator",
            Self::Editors => "editor",
            Self::Compilers => "compiler",
            Self::Publishers => "publisher",
            Self::Series => "series",
            Self::Categories => "category",
        }
    }

    fn index_sql(self) -> &'static str {
        match self {
            Self::Writers => index_sql!("writers", "agents", "display_name"),
            Self::Translators => index_sql!("translators", "agents", "display_name"),
            Self::Editors => index_sql!("editors", "agents", "display_name"),
            Self::Compilers => index_sql!("compilers", "agents", "display_name"),
            Self::Publishers => index_sql!("publishers", "agents", "display_name"),
            Self::Series => index_sql!("series_ids", "series", "name"),
            Self::Categories => index_sql!("category_ids", "categories", "name"),
        }
    }

    fn exists_sql(self) -> &'static str {
        match self {
            Self::Writers
            | Self::Translators
            | Self::Editors
            | Self::Compilers
            | Self::Publishers => "select exists (select 1 from agents where id = $1)",
            Self::Series => "select exists (select 1 from series where id = $1)",
            Self::Categories => "select exists (select 1 from categories where id = $1)",
        }
    }
}

/// One value of a facet.
#[derive(Debug, Serialize)]
struct Entry {
    id: Uuid,
    name: String,
    count: i64,
}

/// Where the next page starts: the hex of the last name's bytes and its id.
struct After {
    name_hex: String,
    id: Uuid,
}

fn after_of(raw: &str) -> Option<After> {
    let (name_hex, id) = raw.split_once('~')?;
    let fine = !name_hex.is_empty()
        && name_hex.len() <= 1_200
        && name_hex.len().is_multiple_of(2)
        && name_hex.chars().all(|c| c.is_ascii_hexdigit());
    fine.then_some(())?;
    Some(After {
        name_hex: name_hex.to_owned(),
        id: Uuid::parse_str(id).ok()?,
    })
}

struct Params {
    after: Option<After>,
    limit: i64,
}

fn params(raw: Option<&str>) -> Result<Params, Failure> {
    let mut found = Params {
        after: None,
        limit: crate::http::DEFAULT_LIMIT,
    };
    let pairs = raw.unwrap_or_default().split('&').filter(|p| !p.is_empty());
    for pair in pairs {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "after" => found.after = Some(after_of(value).ok_or(Failure::Invalid("after"))?),
            "limit" => found.limit = parse_limit(value)?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    Ok(found)
}

async fn index(pool: &PgPool, facet: Facet, found: &Params) -> Result<Page<Entry>, sqlx::Error> {
    let rows = sqlx::query(facet.index_sql())
        .bind(found.after.as_ref().map(|a| a.name_hex.as_str()))
        .bind(found.after.as_ref().map(|a| a.id))
        .bind(found.limit + 1)
        .fetch_all(pool)
        .await?;
    let keep = usize::try_from(found.limit).unwrap_or(0);
    let more = rows.len() > keep;
    let mut items = Vec::with_capacity(keep);
    let mut next = None;
    for row in rows.iter().take(keep) {
        items.push(Entry {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            count: row.try_get("books")?,
        });
        let hex: String = row.try_get("name_hex")?;
        next = Some(format!("{hex}~{}", row.try_get::<Uuid, _>("id")?));
    }
    Ok(Page {
        items,
        next: next.filter(|_| more),
    })
}

/// `GET /api/catalog/browse/{facet}`.
pub(crate) async fn index_route(
    State(state): State<AppState>,
    Path(facet): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Response, Failure> {
    let facet = Facet::parse(&facet).ok_or(Failure::NotFound)?;
    let found = params(raw.as_deref())?;
    Ok(public_json(&index(&state.pool, facet, &found).await?))
}

/// `GET /api/catalog/browse/{facet}/{id}`: the books of one value, as `/books` with the filter.
pub(crate) async fn books_route(
    State(state): State<AppState>,
    Path((facet, id)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Result<Response, Failure> {
    let facet = Facet::parse(&facet).ok_or(Failure::NotFound)?;
    let id = Uuid::parse_str(&id).map_err(|_| Failure::NotFound)?;
    let known: bool = sqlx::query_scalar(facet.exists_sql())
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    if !known {
        return Err(Failure::NotFound);
    }
    respond(&state, raw.as_deref(), Some((facet.param(), id))).await
}
