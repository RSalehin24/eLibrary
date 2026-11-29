//! Agent merge and split (`POST /manage/agents/merge`, `POST /manage/agents/{id}/split`;
//! catalog state machines "Agent merge"). A merge re-points the credits, the publisher links and
//! the aliases of the merged agents to the kept one in one transaction and records what moved in
//! `agent_merges`; a split puts back exactly what that record says and the agent is active again.
//! Both re-index the affected books and append an audit row.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Path, Request, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::manage::operator;
use crate::reply::Failure;
use crate::search_index::reindex;
use crate::signed_in::SignedIn;

/// Most agents one merge may take (my choice).
const MAX_MERGE: usize = 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeBody {
    keep_id: Uuid,
    merge_ids: Vec<Uuid>,
}

type Stamp = (Uuid, sqlx::types::time::OffsetDateTime);

/// Locks the agent and tells whether it is active (not merged).
async fn active(conn: &mut PgConnection, id: Uuid) -> Result<Option<bool>, sqlx::Error> {
    let merged: Option<Option<Uuid>> =
        sqlx::query_scalar("select merged_into from agents where id = $1 for update")
            .bind(id)
            .fetch_optional(conn)
            .await?;
    Ok(merged.map(|into| into.is_none()))
}

/// What a merge moves from one agent, as stored in `agent_merges.moved_credits`.
async fn moved(conn: &mut PgConnection, from: Uuid) -> Result<Value, sqlx::Error> {
    let credits: Vec<(Uuid, String, i16)> =
        sqlx::query_as("select version_id, role, ordinal from credits where agent_id = $1")
            .bind(from)
            .fetch_all(&mut *conn)
            .await?;
    let publishers: Vec<Uuid> =
        sqlx::query_scalar("select id from book_versions where publisher_agent_id = $1")
            .bind(from)
            .fetch_all(&mut *conn)
            .await?;
    let aliases: Vec<(String, String, String, String)> = sqlx::query_as(
        "select alias, script, exact_key, loose_key from agent_aliases where agent_id = $1",
    )
    .bind(from)
    .fetch_all(conn)
    .await?;
    Ok(json!({
        "credits": credits.iter().map(|(v, r, o)| json!([v, r, o])).collect::<Vec<_>>(),
        "publishers": publishers,
        "aliases": aliases.iter().map(|(a, s, e, l)| json!([a, s, e, l])).collect::<Vec<_>>(),
    }))
}

async fn re_point(conn: &mut PgConnection, (from, keep): (Uuid, Uuid)) -> Result<(), sqlx::Error> {
    sqlx::query("update credits set agent_id = $2 where agent_id = $1")
        .bind(from)
        .bind(keep)
        .execute(&mut *conn)
        .await?;
    sqlx::query("update book_versions set publisher_agent_id = $2 where publisher_agent_id = $1")
        .bind(from)
        .bind(keep)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "insert into agent_aliases (agent_id, alias, script, exact_key, loose_key)
         select $2, alias, script, exact_key, loose_key from agent_aliases where agent_id = $1
         on conflict (exact_key, agent_id) do nothing",
    )
    .bind(from)
    .bind(keep)
    .execute(&mut *conn)
    .await?;
    sqlx::query("delete from agent_aliases where agent_id = $1")
        .bind(from)
        .execute(&mut *conn)
        .await?;
    name_as_alias(conn, (from, keep)).await
}

/// The merged agent's own name stays findable as an alias of the kept one.
async fn name_as_alias(
    conn: &mut PgConnection,
    (from, keep): (Uuid, Uuid),
) -> Result<(), sqlx::Error> {
    let (name, exact): (String, String) =
        sqlx::query_as("select display_name, exact_key from agents where id = $1")
            .bind(from)
            .fetch_one(&mut *conn)
            .await?;
    let script = if name.is_ascii() { "latin" } else { "bengali" };
    sqlx::query(
        "insert into agent_aliases (agent_id, alias, script, exact_key, loose_key)
         values ($1, $2, $3, $4, $5)
         on conflict (exact_key, agent_id) do nothing",
    )
    .bind(keep)
    .bind(&name)
    .bind(script)
    .bind(&exact)
    .bind(domain_text::FuzzyKey::new(&name).as_str())
    .execute(conn)
    .await
    .map(drop)
}

async fn merge_one(
    conn: &mut PgConnection,
    (from, keep): (Uuid, Uuid),
    (user, at): Stamp,
) -> Result<(), sqlx::Error> {
    let record = moved(conn, from).await?;
    re_point(conn, (from, keep)).await?;
    sqlx::query("update agents set merged_into = $2, revision = revision + 1 where id = $1")
        .bind(from)
        .bind(keep)
        .execute(&mut *conn)
        .await?;
    sqlx::query("insert into agent_merges (from_agent, into_agent, moved_credits, at, by) values ($1, $2, $3, $4, $5)")
        .bind(from)
        .bind(keep)
        .bind(record)
        .bind(at)
        .bind(user)
        .execute(conn)
        .await
        .map(drop)
}

/// Every book that credits or is published by one of the agents.
async fn books_of(conn: &mut PgConnection, agents: &[Uuid]) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "select distinct v.book_id from book_versions v
          left join credits c on c.version_id = v.id
          where c.agent_id = any($1) or v.publisher_agent_id = any($1)",
    )
    .bind(agents)
    .fetch_all(conn)
    .await
}

async fn audit(
    conn: &mut PgConnection,
    (action, target): (&str, Uuid),
    (user, at, details): (Uuid, sqlx::types::time::OffsetDateTime, Value),
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into audit_log (at, actor, action, target, details) values ($1, $2, $3, $4, $5)",
    )
    .bind(at)
    .bind(format!("user:{user}"))
    .bind(action)
    .bind(target.to_string())
    .bind(details)
    .execute(conn)
    .await
    .map(drop)
}

async fn reindex_all(conn: &mut PgConnection, books: &[Uuid]) -> Result<(), sqlx::Error> {
    for book in books {
        reindex(conn, *book).await?;
    }
    Ok(())
}

fn merge_input(bytes: &[u8]) -> Result<MergeBody, Failure> {
    let body: MergeBody = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid("body"))?;
    let ids = &body.merge_ids;
    let distinct = ids.iter().collect::<std::collections::BTreeSet<_>>().len() == ids.len();
    if ids.is_empty() || ids.len() > MAX_MERGE || !distinct {
        return Err(Failure::Invalid("merge_ids"));
    }
    if ids.contains(&body.keep_id) {
        return Err(Failure::Invalid("keep_id"));
    }
    Ok(body)
}

/// An agent that exists and is not merged yet can take part in a merge.
fn mergeable(state: Option<bool>) -> Result<(), Failure> {
    match state {
        None => Err(Failure::NotFound),
        Some(false) => Err(Failure::Conflict),
        Some(true) => Ok(()),
    }
}

async fn merge(pool: &PgPool, body: &MergeBody, stamp: Stamp) -> Result<(), Failure> {
    let mut tx = pool.begin().await?;
    let mut everyone = body.merge_ids.clone();
    everyone.push(body.keep_id);
    everyone.sort();
    for id in &everyone {
        mergeable(active(&mut tx, *id).await?)?;
    }
    let books = books_of(&mut tx, &everyone).await?;
    for from in &body.merge_ids {
        merge_one(&mut tx, (*from, body.keep_id), stamp).await?;
    }
    reindex_all(&mut tx, &books).await?;
    let details = json!({ "keep_id": body.keep_id, "merged": body.merge_ids });
    audit(
        &mut tx,
        ("agent.merge", body.keep_id),
        (stamp.0, stamp.1, details),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// `POST /api/catalog/manage/agents/merge` with `{keep_id, merge_ids}`: `200` with the kept
/// agent; an unknown agent is `404`, one that is already merged `409 conflict`.
pub(crate) async fn merge_route(
    State(signed): State<Arc<SignedIn>>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    let user = operator(&parts.headers, &signed).await?;
    let bytes = to_bytes(body, 8 * 1024)
        .await
        .map_err(|_| Failure::Invalid("body"))?;
    let input = merge_input(&bytes)?;
    let at = signed.clock.now().to_offset_date_time();
    merge(&signed.pool, &input, (user, at)).await?;
    crate::agents::view(&signed.pool, input.keep_id).await
}

/// The agent and the one it was merged into.
type Pair = (Uuid, Uuid);

/// Puts back what the agent's latest merge moved and makes it active again.
async fn restore(conn: &mut PgConnection, pair: Pair, record: &Value) -> Result<(), sqlx::Error> {
    restore_credits(conn, pair, record).await?;
    restore_publishers(conn, pair, record).await?;
    restore_aliases(conn, pair, record).await
}

async fn restore_credits(
    conn: &mut PgConnection,
    (id, into): Pair,
    record: &Value,
) -> Result<(), sqlx::Error> {
    for item in record
        .get("credits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (version, role, ordinal) = (item.get(0), item.get(1), item.get(2));
        sqlx::query(
            "update credits set agent_id = $1 where agent_id = $2 and version_id = $3::uuid
                and role = $4 and ordinal = $5",
        )
        .bind(id)
        .bind(into)
        .bind(version.and_then(Value::as_str))
        .bind(role.and_then(Value::as_str))
        .bind(
            ordinal
                .and_then(Value::as_i64)
                .and_then(|o| i16::try_from(o).ok()),
        )
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn restore_publishers(
    conn: &mut PgConnection,
    (id, into): Pair,
    record: &Value,
) -> Result<(), sqlx::Error> {
    let versions: Vec<Uuid> = record
        .get("publishers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
        .collect();
    sqlx::query(
        "update book_versions set publisher_agent_id = $1
          where id = any($3) and publisher_agent_id = $2",
    )
    .bind(id)
    .bind(into)
    .bind(versions)
    .execute(conn)
    .await
    .map(drop)
}

/// Takes the merged agent's own-name alias off the kept agent and puts its other aliases back.
async fn restore_aliases(
    conn: &mut PgConnection,
    (id, into): Pair,
    record: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "delete from agent_aliases where agent_id = $1
            and exact_key = (select exact_key from agents where id = $2)",
    )
    .bind(into)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    for item in record
        .get("aliases")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        move_alias_back(conn, (id, into), item).await?;
    }
    Ok(())
}

async fn move_alias_back(
    conn: &mut PgConnection,
    (id, into): Pair,
    item: &Value,
) -> Result<(), sqlx::Error> {
    let part = |i: usize| item.get(i).and_then(Value::as_str);
    sqlx::query("delete from agent_aliases where agent_id = $1 and exact_key = $2")
        .bind(into)
        .bind(part(2))
        .execute(&mut *conn)
        .await?;
    sqlx::query("insert into agent_aliases (agent_id, alias, script, exact_key, loose_key) values ($1, $2, $3, $4, $5) on conflict do nothing")
        .bind(id)
        .bind(part(0))
        .bind(part(1))
        .bind(part(2))
        .bind(part(3))
        .execute(conn)
        .await
        .map(drop)
}

async fn split(pool: &PgPool, id: Uuid, (user, at): Stamp) -> Result<(), Failure> {
    let mut tx = pool.begin().await?;
    let Some(false) = active(&mut tx, id).await? else {
        return Err(Failure::InvalidTransition);
    };
    let row: (Uuid, Value) = sqlx::query_as(
        "select into_agent, moved_credits from agent_merges where from_agent = $1
          order by at desc limit 1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Failure::InvalidTransition)?;
    let books = books_of(&mut tx, &[id, row.0]).await?;
    restore(&mut tx, (id, row.0), &row.1).await?;
    sqlx::query("update agents set merged_into = null, revision = revision + 1 where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let all = books_of(&mut tx, &[id, row.0]).await?;
    reindex_all(&mut tx, &[books, all].concat()).await?;
    audit(
        &mut tx,
        ("agent.split", id),
        (user, at, json!({ "from": row.0 })),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// `POST /api/catalog/manage/agents/{id}/split`: undoes the agent's latest merge; `409
/// invalid_transition` when the agent is not merged.
pub(crate) async fn split_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    request: Request,
) -> Result<Response, Failure> {
    let user = operator(request.headers(), &signed).await?;
    let at = signed.clock.now().to_offset_date_time();
    split(&signed.pool, id, (user, at)).await?;
    crate::agents::view(&signed.pool, id).await
}
