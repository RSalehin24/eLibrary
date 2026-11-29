//! The contributor routes of the management API (`/api/catalog/manage/agents`, scope
//! `manage_catalog`): the list with a name search, one agent with its aliases and credits, and
//! adding an alias. An alias is searchable at once: the books that credit the agent are
//! re-indexed in the same transaction. Merge and split are not built.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use domain_text::{ExactKey, FuzzyKey};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::manage::operator;
use crate::reply::{Failure, private_json};
use crate::search_index::reindex;
use crate::signed_in::SignedIn;

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;
const MAX_ALIAS: usize = 300;
const MAX_QUERY: usize = 200;
/// Most aliases one agent may have (my choice).
const MAX_ALIASES: i64 = 50;

#[derive(Serialize, sqlx::FromRow)]
struct AgentRow {
    id: Uuid,
    kind: String,
    display_name: String,
}

#[derive(Serialize)]
struct AgentView {
    #[serde(flatten)]
    agent: AgentRow,
    aliases: Vec<AliasView>,
}

#[derive(Serialize, sqlx::FromRow)]
struct AliasView {
    alias: String,
    script: String,
}

async fn aliases_of(pool: &PgPool, agent: Uuid) -> Result<Vec<AliasView>, sqlx::Error> {
    sqlx::query_as("select alias, script from agent_aliases where agent_id = $1 order by alias")
        .bind(agent)
        .fetch_all(pool)
        .await
}

/// The list parameters: `q` (a name part), `after` (an agent id) and `limit`.
struct Params {
    q: Option<String>,
    after: Option<Uuid>,
    limit: i64,
}

fn params(raw: Option<&str>) -> Result<Params, Failure> {
    let mut found = Params {
        q: None,
        after: None,
        limit: DEFAULT_LIMIT,
    };
    for pair in raw.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "q" => found.q = Some(name_key(value)?),
            "after" => found.after = Some(agent_id(value)?),
            "limit" => found.limit = value.parse().map_err(|_| Failure::Invalid("limit"))?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    if (1..=MAX_LIMIT).contains(&found.limit) {
        Ok(found)
    } else {
        Err(Failure::Invalid("limit"))
    }
}

fn agent_id(value: &str) -> Result<Uuid, Failure> {
    Uuid::parse_str(value).map_err(|_| Failure::Invalid("after"))
}

/// The exact key of a search text, percent-decoded; empty or too long is refused.
fn name_key(value: &str) -> Result<String, Failure> {
    let decoded = crate::percent::decode(value).ok_or(Failure::Invalid("q"))?;
    let key = ExactKey::new(&decoded);
    if key.as_str().is_empty() || decoded.chars().count() > MAX_QUERY {
        return Err(Failure::Invalid("q"));
    }
    Ok(key.as_str().to_owned())
}

#[derive(Serialize)]
struct Listing {
    items: Vec<AgentView>,
    next: Option<String>,
}

const LIST: &str = "select a.id, a.kind, a.display_name from agents a
    where a.merged_into is null
      and ($1::uuid is null or a.id > $1)
      and ($2::text is null or position($2 in a.exact_key) > 0
           or exists (select 1 from agent_aliases al where al.agent_id = a.id
                       and position($2 in al.exact_key) > 0))
    order by a.id limit $3";

/// `GET /api/catalog/manage/agents`: active agents with their aliases, by id; `q` matches the
/// name or an alias.
pub(crate) async fn list_route(
    State(signed): State<Arc<SignedIn>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let found = params(raw.as_deref())?;
    let mut rows: Vec<AgentRow> = sqlx::query_as(LIST)
        .bind(found.after)
        .bind(&found.q)
        .bind(found.limit + 1)
        .fetch_all(&signed.pool)
        .await?;
    let keep = usize::try_from(found.limit).unwrap_or(0);
    let more = rows.len() > keep;
    rows.truncate(keep);
    let next = rows.last().filter(|_| more).map(|a| a.id.to_string());
    let mut items = Vec::with_capacity(rows.len());
    for agent in rows {
        let aliases = aliases_of(&signed.pool, agent.id).await?;
        items.push(AgentView { agent, aliases });
    }
    Ok(private_json(StatusCode::OK, &Listing { items, next }))
}

#[derive(Serialize, sqlx::FromRow)]
struct CreditView {
    book_id: Uuid,
    slug: String,
    role: String,
}

/// One agent with its aliases as the answer of a change.
pub(crate) async fn view(pool: &PgPool, id: Uuid) -> Result<Response, Failure> {
    let agent = agent_row(pool, id).await?;
    let aliases = aliases_of(pool, id).await?;
    Ok(private_json(StatusCode::OK, &AgentView { agent, aliases }))
}

#[derive(Serialize)]
struct Detail {
    #[serde(flatten)]
    view: AgentView,
    credits: Vec<CreditView>,
}

async fn agent_row(pool: &PgPool, id: Uuid) -> Result<AgentRow, Failure> {
    sqlx::query_as(
        "select id, kind, display_name from agents where id = $1 and merged_into is null",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or(Failure::NotFound)
}

/// `GET /api/catalog/manage/agents/{id}`: the agent, its aliases and the credits of the current
/// (else latest) version of each of its books.
pub(crate) async fn detail_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let agent = agent_row(&signed.pool, id).await?;
    let credits: Vec<CreditView> = sqlx::query_as(
        "select b.id as book_id, b.slug, c.role from credits c
           join book_versions v on v.id = c.version_id
           join books b on b.id = v.book_id
            and v.id = coalesce(b.current_version_id, b.latest_version_id)
          where c.agent_id = $1 and b.deleted_at is null order by b.slug, c.role",
    )
    .bind(id)
    .fetch_all(&signed.pool)
    .await?;
    let aliases = aliases_of(&signed.pool, id).await?;
    let view = AgentView { agent, aliases };
    Ok(private_json(StatusCode::OK, &Detail { view, credits }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewAlias {
    alias: String,
}

/// Bengali when any letter is outside ASCII, else Latin.
fn script_of(alias: &str) -> &'static str {
    if alias.chars().all(|c| c.is_ascii() || c.is_whitespace()) {
        "latin"
    } else {
        "bengali"
    }
}

async fn add(conn: &mut PgConnection, (agent, alias): (Uuid, &str)) -> Result<(), Failure> {
    let (exact, loose) = (ExactKey::new(alias), FuzzyKey::new(alias));
    let count: i64 = sqlx::query_scalar("select count(*) from agent_aliases where agent_id = $1")
        .bind(agent)
        .fetch_one(&mut *conn)
        .await?;
    if exact.as_str().is_empty() || count >= MAX_ALIASES {
        return Err(Failure::Invalid("alias"));
    }
    sqlx::query(
        "insert into agent_aliases (agent_id, alias, script, exact_key, loose_key)
         values ($1, $2, $3, $4, $5) on conflict (exact_key, agent_id) do nothing",
    )
    .bind(agent)
    .bind(alias)
    .bind(script_of(alias))
    .bind(exact.as_str())
    .bind(loose.as_str())
    .execute(&mut *conn)
    .await?;
    reindex_books(conn, agent).await
}

/// Re-indexes every book that credits the agent.
async fn reindex_books(conn: &mut PgConnection, agent: Uuid) -> Result<(), Failure> {
    let books: Vec<Uuid> = sqlx::query_scalar(
        "select distinct v.book_id from credits c join book_versions v on v.id = c.version_id
          where c.agent_id = $1",
    )
    .bind(agent)
    .fetch_all(&mut *conn)
    .await?;
    for book in books {
        reindex(conn, book).await?;
    }
    Ok(())
}

/// `POST /api/catalog/manage/agents/{id}/aliases` with `{alias}`: adds the alias (a repeat is
/// a no-op) and re-indexes the agent's books; answers with the agent.
pub(crate) async fn alias_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    operator(&parts.headers, &signed).await?;
    let bytes = to_bytes(body, 4 * 1024)
        .await
        .map_err(|_| Failure::Invalid("body"))?;
    let new: NewAlias = serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid("body"))?;
    let alias = new.alias.trim();
    if alias.is_empty() || alias.chars().count() > MAX_ALIAS {
        return Err(Failure::Invalid("alias"));
    }
    let agent = agent_row(&signed.pool, id).await?;
    let mut tx = signed.pool.begin().await?;
    add(&mut tx, (id, alias)).await?;
    tx.commit().await?;
    let aliases = aliases_of(&signed.pool, id).await?;
    Ok(private_json(StatusCode::OK, &AgentView { agent, aliases }))
}
