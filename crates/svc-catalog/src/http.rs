//! The public read routes under `/api/catalog`: no session, metadata only (D-34). The gateway
//! rate-limits them; the handlers only read. The signed-in routes are in `signed_in`.

use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::http::HeaderMap;
use axum::http::header::IF_NONE_MATCH;
use axum::response::Response;
use axum::routing::get;
use contracts_http::Page;
use platform_config::EnvSource;
use platform_time::SystemClock;
use sqlx::PgPool;

use crate::blobs::BlobStore;
use crate::browse;
use crate::facets::Filters;
use crate::identity_link::IdentityLink;
pub use crate::internal::Internal;
use crate::internal::{self, peer_verifier};
use crate::reply::{Failure, not_modified, public_image, public_json};
use crate::search_query::{self, Cursor as SearchCursor, MAX_QUERY_CHARS, Query, Sort, Spec};
pub use crate::signed_in::SignedIn;
use crate::slug::SlugParam;
use crate::store::{self, Cursor, Lookup};

pub(crate) const DEFAULT_LIMIT: i64 = 24;
const MAX_LIMIT: i64 = 100;
const UNSUPPORTED: [&str; 1] = ["snapshot"];

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) pool: PgPool,
    blobs: BlobStore,
}

type BuildError = Box<dyn std::error::Error + Send + Sync>;

/// The routes under `/api/catalog` and `/internal` over `blobs`, with the peer token keys of
/// `ELIBRARY_SERVICE_CALLERS` (D-101) and the link to identity.
///
/// # Errors
/// A peer key, catalog's own key or the identity address is missing, malformed or unreadable.
pub fn routes(pool: PgPool, blobs: BlobStore) -> Result<Router, BuildError> {
    let verifier = peer_verifier(&EnvSource)?;
    let public = routes_with(pool.clone(), blobs.clone());
    let signed = SignedIn {
        pool: pool.clone(),
        blobs: blobs.clone(),
        verifier: verifier.clone(),
        clock: Box::new(SystemClock),
        identity: IdentityLink::from_config(&EnvSource)?,
    };
    let internal = Internal {
        pool,
        blobs,
        verifier,
        clock: Box::new(SystemClock),
    };
    Ok(public
        .merge(signed_in_routes_with(signed))
        .merge(internal_routes_with(internal)))
}

/// The signed-in routes under `/api/catalog` (Kindle send and requests, Files tab and EPUB
/// download), which only the gateway
/// may call.
pub fn signed_in_routes_with(signed: SignedIn) -> Router {
    crate::signed_in::routes(signed)
}

/// The routes under `/internal`, checking service tokens at the time `internal.clock` gives.
pub fn internal_routes_with(internal: Internal) -> Router {
    internal::routes(internal)
}

/// The routes under `/api/catalog`, ready to merge into the public router.
pub fn routes_with(pool: PgPool, blobs: BlobStore) -> Router {
    Router::new()
        .route("/api/catalog/books", get(list_route))
        .route("/api/catalog/browse/{facet}", get(browse::index_route))
        .route("/api/catalog/browse/{facet}/{id}", get(browse::books_route))
        .route("/api/catalog/books/{slug}", get(detail_route))
        .route("/api/catalog/books/{slug}/cover", get(cover_route))
        .with_state(AppState { pool, blobs })
}

/// The list parameters this stage supports: `q`, `after`, `limit` and the sorts `recent` (no
/// query) and `relevance` (with a query). Facets and the other sorts arrive later and are refused
/// until then, so they never silently differ.
struct ListQuery {
    after: Option<String>,
    limit: i64,
    q: Option<String>,
    sort: Option<String>,
    filters: Filters,
}

/// What the list route does: newest first, or a search.
enum Plan {
    /// Newest first, no query: the plain browse.
    Recent(Option<Cursor>),
    /// Through the search index: with or without a query, in the named order.
    Ordered(Option<Query>, Sort, Option<SearchCursor>),
}

fn parse_list(raw: Option<&str>) -> Result<(ListQuery, Plan), Failure> {
    let mut query = ListQuery {
        after: None,
        limit: DEFAULT_LIMIT,
        q: None,
        sort: None,
        filters: Filters::default(),
    };
    for pair in raw
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        apply(&mut query, name, value)?;
    }
    let plan = plan_of(&query)?;
    Ok((query, plan))
}

fn apply(query: &mut ListQuery, name: &str, value: &str) -> Result<(), Failure> {
    match name {
        "after" => query.after = Some(value.to_owned()),
        "limit" => query.limit = parse_limit(value)?,
        "q" => query.q = Some(decode(value).ok_or(Failure::Invalid("q"))?),
        "sort" => query.sort = Some(value.to_owned()),
        facet if Filters::is_facet(facet) => {
            query.filters.add(facet, value).map_err(Failure::Invalid)?;
        }
        other if UNSUPPORTED.contains(&other) => return Err(Failure::Invalid("q")),
        _ => {}
    }
    Ok(())
}

fn hex_byte(high: u8, low: u8) -> Option<u8> {
    let text = std::str::from_utf8(&[high, low]).ok()?.to_owned();
    u8::from_str_radix(&text, 16).ok()
}

/// The text of a query value: `+` is a space and `%XX` a byte.
fn decode(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.bytes();
    while let Some(b) = rest.next() {
        let byte = match b {
            b'+' => b' ',
            b'%' => hex_byte(rest.next()?, rest.next()?)?,
            other => other,
        };
        bytes.push(byte);
    }
    String::from_utf8(bytes).ok()
}

fn plan_of(query: &ListQuery) -> Result<Plan, Failure> {
    let (text, sort) = (query.q.as_deref(), query.sort.as_deref());
    let after = query.after.as_deref();
    match (text, sort) {
        (None, None | Some("recent")) => recent_plan(after),
        (None, Some("title")) => ordered(None, Sort::Title, after),
        (Some(_), None | Some("relevance")) => ordered(text, Sort::Relevance, after),
        (Some(_), Some("title")) => ordered(text, Sort::Title, after),
        (Some(_), Some("recent")) => ordered(text, Sort::Recent, after),
        (None | Some(_), Some(_)) => Err(Failure::Invalid("sort")),
    }
}

fn recent_plan(after: Option<&str>) -> Result<Plan, Failure> {
    let cursor = after
        .map(|a| Cursor::parse(a).ok_or(Failure::Invalid("after")))
        .transpose()?;
    Ok(Plan::Recent(cursor))
}

fn ordered(text: Option<&str>, sort: Sort, after: Option<&str>) -> Result<Plan, Failure> {
    let query = text
        .map(|t| {
            let fine = t.chars().count() <= MAX_QUERY_CHARS;
            Query::parse(t)
                .filter(|_| fine)
                .ok_or(Failure::Invalid("q"))
        })
        .transpose()?;
    let cursor = after
        .map(|a| SearchCursor::parse(a, sort).ok_or(Failure::Invalid("after")))
        .transpose()?;
    Ok(Plan::Ordered(query, sort, cursor))
}

pub(crate) fn parse_limit(value: &str) -> Result<i64, Failure> {
    match value.parse::<i64>() {
        Ok(limit) if (1..=MAX_LIMIT).contains(&limit) => Ok(limit),
        Ok(_) | Err(_) => Err(Failure::Invalid("limit")),
    }
}

async fn list_route(
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
) -> Result<Response, Failure> {
    respond(&state, raw.as_deref(), None).await
}

/// The list answer for a raw query string, with one more facet value when the caller is a
/// facet page (`/browse/{facet}/{id}`).
pub(crate) async fn respond(
    state: &AppState,
    raw: Option<&str>,
    extra: Option<(&'static str, uuid::Uuid)>,
) -> Result<Response, Failure> {
    let (mut query, plan) = parse_list(raw)?;
    if let Some((name, id)) = extra {
        let value = id.to_string();
        query.filters.add(name, &value).map_err(Failure::Invalid)?;
    }
    page_of(state, &query, plan).await
}

async fn page_of(state: &AppState, query: &ListQuery, plan: Plan) -> Result<Response, Failure> {
    match plan {
        Plan::Recent(after) => {
            let page = store::list(&state.pool, (after, &query.filters), query.limit).await?;
            Ok(public_json(&Page {
                items: page.cards,
                next: page.next.map(Cursor::encode),
            }))
        }
        Plan::Ordered(search, sort, after) => {
            let spec = Spec {
                query: search.as_ref(),
                sort,
                after: after.as_ref(),
                filters: &query.filters,
            };
            let page = search_query::run(&state.pool, &spec, query.limit).await?;
            Ok(public_json(&Page {
                items: page.cards,
                next: page.next.as_ref().map(SearchCursor::encode),
            }))
        }
    }
}

async fn detail_route(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Response, Failure> {
    let slug = SlugParam::parse(&slug).ok_or(Failure::NotFound)?;
    match store::by_slug(&state.pool, &slug).await? {
        Lookup::Found(detail) => Ok(public_json(&*detail)),
        Lookup::Moved(now) => Err(Failure::Moved(now)),
        Lookup::Missing => Err(Failure::NotFound),
    }
}

async fn cover_route(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let slug = SlugParam::parse(&slug).ok_or(Failure::NotFound)?;
    let cover = store::cover_of(&state.pool, &slug)
        .await?
        .ok_or(Failure::NotFound)?;
    let etag = format!("\"{}\"", cover.blob.as_str());
    let cached = headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|tag| tag.trim() == etag));
    if cached {
        return Ok(not_modified(&etag));
    }
    // why: a missing or altered blob is a server fault; nothing is changed and no body is sent (REQ-CAT-032).
    let bytes = state
        .blobs
        .read(&cover.blob)
        .await?
        .ok_or(Failure::Internal)?;
    Ok(public_image(&cover.media_type, &etag, bytes))
}

#[cfg(test)]
mod tests {
    use super::{Plan, parse_list};

    fn plan(raw: &str) -> Option<Plan> {
        parse_list(Some(raw)).ok().map(|(_, plan)| plan)
    }

    #[test]
    fn defaults_and_accepted_parameters() {
        assert!(
            parse_list(None).is_ok_and(|(query, _)| query.limit == 24 && query.after.is_none())
        );
        assert!(
            parse_list(Some("limit=100&sort=recent")).is_ok_and(|(query, _)| query.limit == 100)
        );
        assert!(matches!(plan("q=abc"), Some(Plan::Ordered(..))));
        assert!(matches!(
            plan("q=abc&sort=relevance"),
            Some(Plan::Ordered(..))
        ));
        assert!(matches!(
            plan("q=%E0%A6%AA%E0%A6%A5"),
            Some(Plan::Ordered(..))
        ));
    }

    #[test]
    fn refuses_bad_limits_cursors_sorts_and_unsupported_filters() {
        let bad = [
            "limit=0",
            "limit=101",
            "limit=x",
            "after=x",
            "sort=nope",
            "sort=relevance",
            "sort=title&after=1-x",
            "q=abc&sort=title&after=s1.0~00000000-0000-0000-0000-000000000001",
            "q=abc&after=1-00000000-0000-0000-0000-000000000001",
            "q=%ZZ",
            "q=",
            "q=%3F%21",
            "writer=1",
        ];
        assert!(bad.iter().all(|raw| parse_list(Some(raw)).is_err()));
    }
}
