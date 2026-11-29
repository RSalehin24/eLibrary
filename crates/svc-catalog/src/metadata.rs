//! The metadata edit (`PATCH /api/catalog/manage/books/{id}/metadata`, catalog state machines
//! "Metadata edit"): title, subtitle, summary and slug of the book's current (else latest)
//! version, under `If-Match` of the book's `revision`. An edited field becomes an operator
//! override (INV-CAT-006), so a later import keeps the edit and flags it stale instead of
//! replacing it; every edit appends a `metadata_revisions` row with old and new values. Credits,
//! series, categories, publisher and `preview_chars` are not editable yet.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Path, Request, State};
use axum::http::header::HeaderName;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use domain_text::{DisplayText, ExactKey, FuzzyKey};
use platform_time::Instant;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::blobs::BlobId;
use crate::intake::{Credit, CreditBody, IntakeError, parse_credits};
use crate::manage::operator;
use crate::reply::{CatalogCode, Failure, private_json};
use crate::search_index::reindex;
use crate::signed_in::SignedIn;
use crate::slug::SlugParam;
use crate::taxonomy::{self, SeriesBody};

const IF_MATCH: HeaderName = HeaderName::from_static("if-match");
const MAX_BODY: usize = 32 * 1024;
const MAX_TITLE: usize = 500;
const MAX_SHORT: usize = 500;
const MAX_SUMMARY: usize = 10_000;
const MAX_SLUG: usize = 200;
/// The key version the stored title keys are made with (`publish::KEY_VERSION`).
const KEY_VERSION: i32 = crate::publish::KEY_VERSION;

/// What a patch does to an optional field: leaves it, clears it (`null`) or sets it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Field {
    #[default]
    Keep,
    Clear,
    Set(String),
}

/// `null` and a missing field differ: `null` clears the field.
fn nullable<'de, D: Deserializer<'de>>(d: D) -> Result<Field, D::Error> {
    Ok(match Option::<String>::deserialize(d)? {
        None => Field::Clear,
        Some(text) => Field::Set(text),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    title: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    subtitle: Field,
    #[serde(default, deserialize_with = "nullable")]
    summary: Field,
    slug: Option<String>,
    credits: Option<Vec<CreditBody>>,
    series: Option<Vec<SeriesBody>>,
    categories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "nullable")]
    publisher: Field,
}

/// A checked edit: each field is `None` (not touched) or its new value.
struct Edit {
    title: Option<String>,
    subtitle: Field,
    summary: Field,
    slug: Option<String>,
    credits: Option<Vec<Credit>>,
    series: Option<Value>,
    categories: Option<Value>,
    publisher: Field,
}

fn text(value: &str, (field, most): (&'static str, usize)) -> Result<String, Failure> {
    let shown = DisplayText::new(value);
    let long = shown.as_str().chars().count() > most;
    if shown.as_str().is_empty() || long {
        return Err(Failure::Invalid(field));
    }
    Ok(shown.as_str().to_owned())
}

fn optional(value: Field, rule: (&'static str, usize)) -> Result<Field, Failure> {
    match value {
        Field::Set(raw) => Ok(Field::Set(text(&raw, rule)?)),
        other @ (Field::Keep | Field::Clear) => Ok(other),
    }
}

/// The checked credits of a patch: the intake rules, so `no_credit` guards the edit too.
fn credits_of(raw: Option<Vec<CreditBody>>) -> Result<Option<Vec<Credit>>, Failure> {
    raw.map(|list| {
        parse_credits(&list).map_err(|error| match error {
            IntakeError::NoCredit => Failure::Catalog(CatalogCode::NoCredit),
            IntakeError::Invalid(field) => Failure::Invalid(field),
        })
    })
    .transpose()
}

fn publisher_of(value: Field) -> Result<Field, Failure> {
    match value {
        Field::Set(raw) => Ok(Field::Set(taxonomy::publisher_of(&raw)?)),
        other @ (Field::Keep | Field::Clear) => Ok(other),
    }
}

/// The slug of a patch, checked.
fn slug_of(raw: Option<String>) -> Result<Option<String>, Failure> {
    raw.map(|raw| {
        let fine = raw.chars().count() <= MAX_SLUG;
        SlugParam::parse(&raw)
            .filter(|_| fine)
            .map(|s| s.as_str().to_owned())
            .ok_or(Failure::Invalid("slug"))
    })
    .transpose()
}

fn checked(patch: Patch) -> Result<Edit, Failure> {
    let slug = slug_of(patch.slug)?;
    let edit = Edit {
        title: patch
            .title
            .map(|t| text(&t, ("title", MAX_TITLE)))
            .transpose()?,
        subtitle: optional(patch.subtitle, ("subtitle", MAX_SHORT))?,
        summary: optional(patch.summary, ("summary", MAX_SUMMARY))?,
        slug,
        credits: credits_of(patch.credits)?,
        series: patch.series.map(taxonomy::series_of).transpose()?,
        categories: patch
            .categories
            .map(|c| taxonomy::categories_of(&c))
            .transpose()?,
        publisher: publisher_of(patch.publisher)?,
    };
    let touched = edit.title.is_some()
        || edit.credits.is_some()
        || edit.series.is_some()
        || edit.categories.is_some()
        || edit.publisher != Field::Keep
        || edit.subtitle != Field::Keep
        || edit.summary != Field::Keep
        || edit.slug.is_some();
    touched.then_some(edit).ok_or(Failure::Invalid("body"))
}

/// The revision `If-Match` names: a number, with or without quotes.
fn if_match(headers: &HeaderMap) -> Result<i64, Failure> {
    headers
        .get(IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().trim_matches('"').parse().ok())
        .ok_or(Failure::Invalid("If-Match"))
}

/// What the book holds before the edit.
struct Before {
    revision: i64,
    version: Uuid,
    slug: String,
    title: String,
    subtitle: Option<String>,
    summary: Option<String>,
    credits: Value,
    series: Value,
    categories: Value,
    publisher: Value,
}

/// Credits as canonical JSON: roles in name order, names in their order within the role.
fn canonical(pairs: &[(String, String)]) -> Value {
    let mut by_role: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (role, name) in pairs {
        by_role.entry(role).or_default().push(name);
    }
    let list: Vec<Value> = by_role
        .into_iter()
        .flat_map(|(role, names)| {
            names
                .into_iter()
                .map(move |n| json!({"role": role, "name": n}))
        })
        .collect();
    Value::Array(list)
}

async fn credit_json(conn: &mut PgConnection, version: Uuid) -> Result<Value, sqlx::Error> {
    let pairs: Vec<(String, String)> = sqlx::query_as(
        "select c.role, coalesce(a.display_name, c.raw_name) from credits c
           left join agents a on a.id = c.agent_id where c.version_id = $1
          order by c.role, c.ordinal",
    )
    .bind(version)
    .fetch_all(conn)
    .await?;
    Ok(canonical(&pairs))
}

async fn load(conn: &mut PgConnection, book: Uuid) -> Result<Before, Failure> {
    let row = sqlx::query(
        "select b.revision, b.slug, v.id as version, v.title, v.subtitle, v.summary
           from books b join book_versions v on v.id = coalesce(b.current_version_id, b.latest_version_id)
          where b.id = $1 and b.deleted_at is null for update of b",
    )
    .bind(book)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(Failure::NotFound)?;
    let version: Uuid = row.try_get("version")?;
    let [series, categories, publisher] = taxonomy::current(conn, version).await?;
    Ok(Before {
        revision: row.try_get("revision")?,
        version,
        slug: row.try_get("slug")?,
        title: row.try_get("title")?,
        subtitle: row.try_get("subtitle")?,
        summary: row.try_get("summary")?,
        credits: credit_json(conn, version).await?,
        series,
        categories,
        publisher,
    })
}

/// The JSON of a field's new value, `None` when the edit leaves it.
fn set_value(field: &Field) -> Option<Value> {
    match field {
        Field::Keep => None,
        Field::Clear => Some(Value::Null),
        Field::Set(text) => Some(json!(text)),
    }
}

type Changes = BTreeMap<&'static str, (Value, Value)>;

/// Field to `[old, new]` for every field the edit really changes.
fn changes(before: &Before, edit: &Edit) -> Changes {
    let wanted = [
        (
            "title",
            json!(before.title),
            edit.title.as_ref().map(|t| json!(t)),
        ),
        (
            "subtitle",
            json!(before.subtitle),
            set_value(&edit.subtitle),
        ),
        ("summary", json!(before.summary), set_value(&edit.summary)),
        (
            "slug",
            json!(before.slug),
            edit.slug.as_ref().map(|s| json!(s)),
        ),
        (
            "credits",
            before.credits.clone(),
            edit.credits.as_deref().map(credit_value),
        ),
    ];
    let all = wanted
        .into_iter()
        .filter_map(|(field, old, new)| Some((field, (old, new?))))
        .filter(|(_, (old, new))| old != new);
    all.chain(taxonomy_changes(before, edit)).collect()
}

/// Replaces the version's credits with these (agents found by exact key or created).
async fn replace_credits(
    conn: &mut PgConnection,
    version: Uuid,
    credits: &[Credit],
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from credits where version_id = $1")
        .bind(version)
        .execute(&mut *conn)
        .await?;
    crate::publish::insert_credits(conn, version, credits).await
}

/// The canonical JSON of checked credits.
fn credit_value(credits: &[Credit]) -> Value {
    let pairs: Vec<(String, String)> = credits
        .iter()
        .map(|c| (c.role.as_str().to_owned(), c.name.as_str().to_owned()))
        .collect();
    canonical(&pairs)
}

/// The series, categories and publisher entries of [`changes`].
fn taxonomy_changes(before: &Before, edit: &Edit) -> Changes {
    let wanted = [
        ("series", before.series.clone(), edit.series.clone()),
        (
            "categories",
            before.categories.clone(),
            edit.categories.clone(),
        ),
        (
            "publisher",
            before.publisher.clone(),
            set_value(&edit.publisher),
        ),
    ];
    let all = wanted
        .into_iter()
        .filter_map(|(field, old, new)| Some((field, (old, new?))))
        .filter(|(_, (old, new))| old != new);
    all.collect()
}

fn new_value(all: &Changes, field: &str) -> Option<Value> {
    all.get(field).map(|(_, new)| new.clone())
}

async fn write_version(
    conn: &mut PgConnection,
    (before, all): (&Before, &Changes),
) -> Result<(), sqlx::Error> {
    let title = new_value(all, "title");
    let title = title.as_ref().and_then(Value::as_str);
    let (exact, loose) = title.map_or((None, None), |t| {
        (
            Some(ExactKey::new(t).as_str().to_owned()),
            Some(FuzzyKey::new(t).as_str().to_owned()),
        )
    });
    sqlx::query(
        "update book_versions set
            title = coalesce($2, title), title_exact_key = coalesce($3, title_exact_key),
            title_loose_key = coalesce($4, title_loose_key), key_version = $5,
            subtitle = case when $6 then $7 else subtitle end,
            summary = case when $8 then $9 else summary end
          where id = $1",
    )
    .bind(before.version)
    .bind(title)
    .bind(exact)
    .bind(loose)
    .bind(KEY_VERSION)
    .bind(all.contains_key("subtitle"))
    .bind(new_value(all, "subtitle").and_then(|v| v.as_str().map(str::to_owned)))
    .bind(all.contains_key("summary"))
    .bind(new_value(all, "summary").and_then(|v| v.as_str().map(str::to_owned)))
    .execute(conn)
    .await
    .map(drop)
}

async fn write_slug(
    conn: &mut PgConnection,
    book: Uuid,
    (slug, at): (&str, sqlx::types::time::OffsetDateTime),
) -> Result<(), Failure> {
    sqlx::query(
        "insert into book_slugs (slug, book_id, created_at) values ($1, $2, $3)
         on conflict (slug) do nothing",
    )
    .bind(slug)
    .bind(book)
    .bind(at)
    .execute(&mut *conn)
    .await?;
    let mine: bool = sqlx::query_scalar(
        "select exists (select 1 from book_slugs where slug = $1 and book_id = $2)",
    )
    .bind(slug)
    .bind(book)
    .fetch_one(&mut *conn)
    .await?;
    if !mine {
        return Err(Failure::Catalog(CatalogCode::SlugTaken));
    }
    sqlx::query("update books set slug = $2 where id = $1")
        .bind(book)
        .bind(slug)
        .execute(conn)
        .await
        .map(drop)
        .map_err(Failure::from)
}

async fn write_overrides(
    conn: &mut PgConnection,
    (book, user): (Uuid, Uuid),
    (all, at): (&Changes, sqlx::types::time::OffsetDateTime),
) -> Result<(), sqlx::Error> {
    for (field, (old, new)) in all.iter().filter(|(f, _)| **f != "slug") {
        let source = BlobId::of(old.to_string().as_bytes());
        sqlx::query(
            "insert into field_overrides (book_id, field, value, set_by, set_at, source_value_hash, stale)
             values ($1, $2, $3, $4, $5, $6, false)
             on conflict (book_id, field) do update
                set value = excluded.value, set_by = excluded.set_by, set_at = excluded.set_at,
                    stale = false",
        )
        .bind(book)
        .bind(*field)
        .bind(new)
        .bind(user)
        .bind(at)
        .bind(source.as_str())
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

async fn write_history(
    conn: &mut PgConnection,
    (book, before): (Uuid, &Before),
    (all, user, at): (&Changes, Uuid, sqlx::types::time::OffsetDateTime),
) -> Result<(), sqlx::Error> {
    let changed: BTreeMap<&str, [&Value; 2]> = all.iter().map(|(f, (o, n))| (*f, [o, n])).collect();
    let snapshot = sqlx::query_scalar::<_, Value>(
        "select jsonb_build_object('title', v.title, 'subtitle', v.subtitle, 'language', v.language,
                'edition_label', v.edition_label, 'summary', v.summary, 'slug', b.slug)
           from book_versions v join books b on b.id = v.book_id where v.id = $1",
    )
    .bind(before.version)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(
        "insert into metadata_revisions (id, book_id, version_id, revision_no, source, changed_by,
             changed_at, changes, snapshot)
         values ($1, $2, $3, (select coalesce(max(revision_no), 0) + 1 from metadata_revisions where book_id = $2),
                 'operator', $4, $5, $6, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(book)
    .bind(before.version)
    .bind(format!("user:{user}"))
    .bind(at)
    .bind(json!(changed))
    .bind(snapshot)
    .execute(conn)
    .await
    .map(drop)
}

/// Writes the series, categories and publisher the edit changed; a series number another
/// volume of that series already has is a `409 conflict`.
async fn write_taxonomy(
    conn: &mut PgConnection,
    version: Uuid,
    all: &Changes,
) -> Result<(), Failure> {
    let changed = ["series", "categories", "publisher"]
        .into_iter()
        .filter_map(|field| all.get(field).map(|(_, new)| (field, new)));
    for (field, new) in changed {
        taxonomy::write(&mut *conn, version, (field, new))
            .await
            .map_err(unique_conflict)?;
    }
    Ok(())
}

/// A unique-key violation (a series number already taken) is a conflict; anything else a fault.
fn unique_conflict(error: sqlx::Error) -> Failure {
    let code = error
        .as_database_error()
        .and_then(sqlx::error::DatabaseError::code);
    if code.as_deref() == Some("23505") {
        Failure::Conflict
    } else {
        Failure::from(error)
    }
}

/// The changed fields in their tables: version row, credits, slug and the overrides.
async fn write_all(
    conn: &mut PgConnection,
    (book, user, at): (Uuid, Uuid, sqlx::types::time::OffsetDateTime),
    (before, all, edit): (&Before, &Changes, &Edit),
) -> Result<(), Failure> {
    write_version(&mut *conn, (before, all)).await?;
    if let Some(credits) = edit
        .credits
        .as_deref()
        .filter(|_| all.contains_key("credits"))
    {
        replace_credits(&mut *conn, before.version, credits).await?;
    }
    if let Some((_, Value::String(slug))) = all.get("slug") {
        write_slug(&mut *conn, book, (slug, at)).await?;
    }
    write_taxonomy(&mut *conn, before.version, all).await?;
    write_overrides(conn, (book, user), (all, at)).await?;
    Ok(())
}

async fn apply(
    pool: &PgPool,
    (book, user, expected): (Uuid, Uuid, i64),
    (edit, now): (&Edit, Instant),
) -> Result<(), Failure> {
    let mut tx = pool.begin().await?;
    let before = load(&mut tx, book).await?;
    if before.revision != expected {
        return Err(Failure::StaleRevision);
    }
    let all = changes(&before, edit);
    if all.is_empty() {
        return Ok(());
    }
    let at = now.to_offset_date_time();
    write_all(&mut tx, (book, user, at), (&before, &all, edit)).await?;
    write_history(&mut tx, (book, &before), (&all, user, at)).await?;
    sqlx::query("update books set revision = revision + 1, updated_at = $2 where id = $1")
        .bind(book)
        .bind(at)
        .execute(&mut *tx)
        .await?;
    reindex(&mut tx, book).await?;
    tx.commit().await?;
    Ok(())
}

/// `PATCH /api/catalog/manage/books/{id}/metadata` with `If-Match: <revision>`: `200` with the
/// book; an edit that changes nothing leaves the revision as it was; `412 stale_revision`,
/// `409 slug_taken`, `422 validation_failed`.
pub(crate) async fn patch_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    let user = operator(&parts.headers, &signed).await?;
    let expected = if_match(&parts.headers)?;
    let bytes = to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| Failure::Invalid("body"))?;
    let patch: Patch = serde_json::from_slice(&bytes).map_err(|_| Failure::Invalid("body"))?;
    let edit = checked(patch)?;
    apply(
        &signed.pool,
        (id, user, expected),
        (&edit, signed.clock.now()),
    )
    .await?;
    crate::manage::one(&signed.pool, id).await
}

/// `GET /api/catalog/manage/books/{id}/metadata-history`: the revisions, newest first.
pub(crate) async fn history_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let exists: bool = sqlx::query_scalar("select exists (select 1 from books where id = $1)")
        .bind(id)
        .fetch_one(&signed.pool)
        .await?;
    if !exists {
        return Err(Failure::NotFound);
    }
    let rows: Vec<(i32, String, String, Value)> = sqlx::query_as(
        "select revision_no, source, changed_by, changes from metadata_revisions
          where book_id = $1 order by revision_no desc limit 200",
    )
    .bind(id)
    .fetch_all(&signed.pool)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|(no, source, by, changes)| {
            json!({"revision_no": no, "source": source, "changed_by": by, "changes": changes})
        })
        .collect();
    Ok(private_json(StatusCode::OK, &json!({ "items": items })))
}

/// The edited field names, as static strings (only these three can be overridden).
fn static_field(field: &str) -> &'static str {
    match field {
        "subtitle" => "subtitle",
        "summary" => "summary",
        _ => "title",
    }
}

/// Keeps operator edits across a new version (INV-CAT-006): each override replaces the value the
/// import just wrote, and is flagged stale when the import's value differs from the one the
/// operator edited away from. Runs in the publish transaction, right after the version row.
///
/// # Errors
/// On a database error.
pub(crate) async fn apply_overrides(
    conn: &mut PgConnection,
    (book, version): (Uuid, Uuid),
) -> Result<(), sqlx::Error> {
    let overrides: Vec<(String, Value, String)> = sqlx::query_as(
        "select field, value, source_value_hash from field_overrides where book_id = $1",
    )
    .bind(book)
    .fetch_all(&mut *conn)
    .await?;
    if overrides.is_empty() {
        return Ok(());
    }
    let source = imported_values(conn, version).await?;
    for (_, value, hash) in overrides.iter().filter(|(f, _, _)| f == "credits") {
        let imported = credit_json(conn, version).await?;
        let stale = BlobId::of(imported.to_string().as_bytes()).as_str() != hash;
        keep_credits(conn, (book, version), (value, stale)).await?;
    }
    carry_taxonomy(conn, (book, version), &overrides).await?;
    for (field, value, hash) in overrides
        .iter()
        .filter(|(f, _, _)| source.contains_key(f.as_str()))
    {
        let imported = source.get(field.as_str()).map_or(Value::Null, Clone::clone);
        let stale = BlobId::of(imported.to_string().as_bytes()).as_str() != hash;
        let all = BTreeMap::from([(static_field(field), (imported, value.clone()))]);
        keep_edit(conn, (book, version), (&all, field, stale)).await?;
    }
    Ok(())
}

/// Carries the edited series, categories and publisher to the new version.
async fn carry_taxonomy(
    conn: &mut PgConnection,
    (book, version): (Uuid, Uuid),
    overrides: &[(String, Value, String)],
) -> Result<(), sqlx::Error> {
    let [series, categories, publisher] = taxonomy::current(conn, version).await?;
    let imported = [
        ("series", series),
        ("categories", categories),
        ("publisher", publisher),
    ];
    let carried = overrides
        .iter()
        .filter(|(f, _, _)| imported.iter().any(|(name, _)| name == f));
    for (field, value, hash) in carried {
        let source = imported
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, v)| v);
        let stale = source.is_none_or(|v| BlobId::of(v.to_string().as_bytes()).as_str() != hash);
        taxonomy::write(&mut *conn, version, (field, value)).await?;
        sqlx::query("update field_overrides set stale = $3 where book_id = $1 and field = $2")
            .bind(book)
            .bind(field)
            .bind(stale)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Writes the edited credits over the imported ones and sets the override's stale flag.
async fn keep_credits(
    conn: &mut PgConnection,
    (book, version): (Uuid, Uuid),
    (value, stale): (&Value, bool),
) -> Result<(), sqlx::Error> {
    let bodies: Vec<CreditBody> = serde_json::from_value(value.clone()).unwrap_or_default();
    if let Ok(credits) = parse_credits(&bodies) {
        replace_credits(conn, version, &credits).await?;
    }
    sqlx::query("update field_overrides set stale = $2 where book_id = $1 and field = 'credits'")
        .bind(book)
        .bind(stale)
        .execute(conn)
        .await
        .map(drop)
}

/// The text fields the import just wrote, by name.
async fn imported_values(
    conn: &mut PgConnection,
    version: Uuid,
) -> Result<BTreeMap<&'static str, Value>, sqlx::Error> {
    let row = sqlx::query("select title, subtitle, summary from book_versions where id = $1")
        .bind(version)
        .fetch_one(conn)
        .await?;
    Ok(BTreeMap::from([
        ("title", json!(row.try_get::<String, _>("title")?)),
        (
            "subtitle",
            json!(row.try_get::<Option<String>, _>("subtitle")?),
        ),
        (
            "summary",
            json!(row.try_get::<Option<String>, _>("summary")?),
        ),
    ]))
}

/// Writes the edited value over the imported one and sets the override's stale flag.
async fn keep_edit(
    conn: &mut PgConnection,
    (book, version): (Uuid, Uuid),
    (all, field, stale): (&Changes, &str, bool),
) -> Result<(), sqlx::Error> {
    let before = Before {
        revision: 0,
        version,
        slug: String::new(),
        title: String::new(),
        subtitle: None,
        summary: None,
        credits: Value::Null,
        series: Value::Null,
        categories: Value::Null,
        publisher: Value::Null,
    };
    write_version(&mut *conn, (&before, all)).await?;
    sqlx::query("update field_overrides set stale = $3 where book_id = $1 and field = $2")
        .bind(book)
        .bind(field)
        .bind(stale)
        .execute(conn)
        .await
        .map(drop)
}
