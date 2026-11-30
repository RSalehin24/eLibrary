//! Highlights and notes of one account (reader contract, "Progress, bookmarks, highlights,
//! notes"): a highlight is a quote with a colour; the note is a field of it. Created while
//! reading (ticket), edited and deleted by id with the session only. Row-level security binds
//! every statement to the caller's `app.user_id`.

use platform_time::Instant;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::personal::Anchor;

/// The five colours, defined once; the table's check and the web's tokens follow this list (my
/// names; the contract fixes only the number).
pub const COLORS: [&str; 5] = ["yellow", "green", "blue", "pink", "purple"];
/// The two kinds: a plain highlight and a saved quote.
pub const KINDS: [&str; 2] = ["highlight", "quote"];
/// Most highlights one account keeps of one book.
pub const MAX_PER_BOOK: i64 = 5000;
/// Longest note, in characters.
pub const MAX_NOTE: usize = 10_000;

/// A stored highlight.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Highlight {
    pub id: Uuid,
    pub anchor: Value,
    pub anchored_version: Uuid,
    pub anchor_state: String,
    pub color: String,
    pub kind: String,
    pub note: Option<String>,
    pub revision: i64,
}

const COLUMNS: &str = "id, anchor, anchored_version, anchor_state, color, kind, note, revision";

/// A highlight the client sends.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewHighlight {
    pub anchor: Anchor,
    pub color: String,
    pub kind: String,
    pub note: Option<String>,
}

fn note_fits(note: Option<&str>) -> bool {
    note.is_none_or(|text| text.chars().count() <= MAX_NOTE)
}

impl NewHighlight {
    /// The first field outside its bound: the anchor (it must carry a quote, since a highlight
    /// marks text), the colour, the kind or the note.
    #[must_use]
    pub fn invalid_field(&self) -> Option<&'static str> {
        first_invalid(self)
    }
}

fn first_invalid(new: &NewHighlight) -> Option<&'static str> {
    let anchor_ok = new.anchor.valid() && new.anchor.quote.is_some();
    let color_ok = COLORS.contains(&new.color.as_str());
    let kind_ok = KINDS.contains(&new.kind.as_str());
    match (anchor_ok, color_ok, kind_ok, note_fits(new.note.as_deref())) {
        (false, _, _, _) => Some("anchor"),
        (_, false, _, _) => Some("color"),
        (_, _, false, _) => Some("kind"),
        (_, _, _, false) => Some("note"),
        (true, true, true, true) => None,
    }
}

/// What `create` needs besides the new highlight.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    pub id: Uuid,
    pub version: Uuid,
    pub now: Instant,
}

/// Creates the highlight; `None` when the book already has [`MAX_PER_BOOK`].
///
/// # Errors
/// The database refused, or the anchor could not be stored.
pub async fn create(
    connection: &mut PgConnection,
    (user, book): (Uuid, Uuid),
    (new, place): (&NewHighlight, Placement),
) -> Result<Option<Highlight>, sqlx::Error> {
    let anchor = serde_json::to_value(&new.anchor).map_err(|e| sqlx::Error::Encode(e.into()))?;
    let at = place.now.to_offset_date_time();
    let sql = format!(
        "insert into highlights (id, user_id, book_id, anchor, anchored_version, anchor_state, color, kind, note, revision, created_at, updated_at)
         select $1, $2, $3, $4, $5, 'placed', $6, $7, $8, 1, $9, $9
         where (select count(*) from highlights where user_id = $2 and book_id = $3) < $10
         returning {COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(place.id)
        .bind(user)
        .bind(book)
        .bind(anchor)
        .bind(place.version)
        .bind(&new.color)
        .bind(&new.kind)
        .bind(&new.note)
        .bind(at)
        .bind(MAX_PER_BOOK)
        .fetch_optional(connection)
        .await
}

/// The user's highlights of one book, oldest first.
///
/// # Errors
/// The database refused.
pub async fn list(
    connection: &mut PgConnection,
    (user, book): (Uuid, Uuid),
) -> Result<Vec<Highlight>, sqlx::Error> {
    let sql = format!(
        "select {COLUMNS} from highlights where user_id = $1 and book_id = $2 order by created_at, id"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(user)
        .bind(book)
        .fetch_all(connection)
        .await
}

/// A change to a highlight: each field is left alone when absent; `note` is `Some(None)` to
/// clear it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Edit {
    pub color: Option<String>,
    pub kind: Option<String>,
    pub note: Option<Option<String>>,
}

/// Reads an edit from a JSON body: only `color`, `kind` and `note` (a text, or `null` to clear)
/// are known, at least one is required, and each must be in its bound.
///
/// # Errors
/// The name of the first field that is unknown or out of bounds.
pub fn parse_edit(body: &[u8]) -> Result<Edit, &'static str> {
    let map: Map<String, Value> = serde_json::from_slice(body).map_err(|_| "body")?;
    if map.is_empty()
        || map
            .keys()
            .any(|k| !matches!(k.as_str(), "color" | "kind" | "note"))
    {
        return Err("body");
    }
    let edit = Edit {
        color: text_field(&map, "color")?,
        kind: text_field(&map, "kind")?,
        note: match map.get("note") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(text)) => Some(Some(text.clone())),
            Some(_) => return Err("note"),
        },
    };
    check_edit(&edit)?;
    Ok(edit)
}

fn text_field(
    map: &Map<String, Value>,
    name: &'static str,
) -> Result<Option<String>, &'static str> {
    match map.get(name) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(name),
    }
}

fn check_edit(edit: &Edit) -> Result<(), &'static str> {
    let color_ok = edit.color.as_deref().is_none_or(|c| COLORS.contains(&c));
    let kind_ok = edit.kind.as_deref().is_none_or(|k| KINDS.contains(&k));
    let note_ok = note_fits(edit.note.as_ref().and_then(Option::as_deref));
    match (color_ok, kind_ok, note_ok) {
        (false, _, _) => Err("color"),
        (_, false, _) => Err("kind"),
        (_, _, false) => Err("note"),
        (true, true, true) => Ok(()),
    }
}

/// What an edit did.
#[derive(Debug, PartialEq)]
pub enum Edited {
    Updated(Highlight),
    /// The stored revision is not the one the client saw.
    Stale,
    /// No such highlight of this user's.
    Missing,
}

/// Applies `edit` when the stored revision is `seen`; the revision rises by one.
///
/// # Errors
/// The database refused.
pub async fn edit(
    connection: &mut PgConnection,
    (user, id): (Uuid, Uuid),
    (edit, seen, now): (&Edit, i64, Instant),
) -> Result<Edited, sqlx::Error> {
    let updated = update_row(connection, (user, id), (edit, seen, now)).await?;
    if let Some(found) = updated {
        return Ok(Edited::Updated(found));
    }
    let exists: bool = sqlx::query_scalar(
        "select exists (select 1 from highlights where user_id = $1 and id = $2)",
    )
    .bind(user)
    .bind(id)
    .fetch_one(connection)
    .await?;
    Ok(if exists {
        Edited::Stale
    } else {
        Edited::Missing
    })
}

async fn update_row(
    connection: &mut PgConnection,
    (user, id): (Uuid, Uuid),
    (edit, seen, now): (&Edit, i64, Instant),
) -> Result<Option<Highlight>, sqlx::Error> {
    let sql = format!(
        "update highlights set color = coalesce($3, color), kind = coalesce($4, kind),
                note = case when $5 then $6 else note end, revision = revision + 1, updated_at = $7
          where user_id = $1 and id = $2 and revision = $8 returning {COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(user)
        .bind(id)
        .bind(&edit.color)
        .bind(&edit.kind)
        .bind(edit.note.is_some())
        .bind(edit.note.clone().flatten())
        .bind(now.to_offset_date_time())
        .bind(seen)
        .fetch_optional(connection)
        .await
}

/// Deletes one of the user's highlights; false when there is no such highlight of theirs.
///
/// # Errors
/// The database refused.
pub async fn delete(
    connection: &mut PgConnection,
    (user, id): (Uuid, Uuid),
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("delete from highlights where user_id = $1 and id = $2")
        .bind(user)
        .bind(id)
        .execute(connection)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// One highlight of the export, with the book it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Exported {
    pub book_id: Uuid,
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub highlight: Highlight,
}

/// Every highlight of the user.
///
/// # Errors
/// The database refused.
pub async fn export(
    connection: &mut PgConnection,
    user: Uuid,
) -> Result<Vec<Exported>, sqlx::Error> {
    let sql = format!(
        "select book_id, {COLUMNS} from highlights where user_id = $1 order by book_id, created_at, id"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(user)
        .fetch_all(connection)
        .await
}

/// One entry of the notes list: a highlight with the book's slug for the deep link.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Note {
    pub id: Uuid,
    pub book_id: Uuid,
    /// The slug of the book's newest live copy; `None` when the book has none now.
    pub slug: Option<String>,
    pub anchor: Value,
    pub anchor_state: String,
    pub color: String,
    pub kind: String,
    pub note: Option<String>,
    pub revision: i64,
    /// Microseconds since the epoch; the paging cursor is built from it.
    pub updated_micros: i64,
}

/// The user's highlights across books, most recently changed first, after the cursor
/// `(micros, id)`; orphaned anchors are listed too.
///
/// # Errors
/// The database refused.
pub async fn notes(
    connection: &mut PgConnection,
    user: Uuid,
    (after, limit): (Option<(i64, Uuid)>, i64),
) -> Result<Vec<Note>, sqlx::Error> {
    let (micros, id) = after.unwrap_or((i64::MAX, Uuid::max()));
    sqlx::query_as(
        "select h.id, h.book_id, c.slug, h.anchor, h.anchor_state, h.color, h.kind, h.note, h.revision,
                (extract(epoch from h.updated_at) * 1000000)::bigint as updated_micros
         from highlights h
         left join lateral (select slug from reading_copies
                            where book_id = h.book_id and state <> 'withdrawn'
                            order by (state = 'ready') desc, created_at desc limit 1) c on true
         where h.user_id = $1
           and ((extract(epoch from h.updated_at) * 1000000)::bigint, h.id) < ($2, $3)
         order by h.updated_at desc, h.id desc
         limit $4",
    )
    .bind(user)
    .bind(micros)
    .bind(id)
    .bind(limit)
    .fetch_all(connection)
    .await
}

/// The export as Markdown: one section per book, one bullet per highlight with its colour, the
/// quoted text and the note. Books are named by slug, or by id when the book has no live copy.
/// The items come grouped by book, as [`export`] orders them.
#[must_use]
pub fn markdown(items: &[(Option<String>, Exported)]) -> String {
    let body: String = items
        .iter()
        .enumerate()
        .map(|(index, entry)| section(index.checked_sub(1).and_then(|i| items.get(i)), entry))
        .collect();
    format!("# Highlights and notes\n{body}")
}

/// One item's text: a heading when its book differs from the previous item's, then its bullet.
fn section(
    previous: Option<&(Option<String>, Exported)>,
    (slug, item): &(Option<String>, Exported),
) -> String {
    let same_book = previous.is_some_and(|(_, before)| before.book_id == item.book_id);
    let name = slug.clone().unwrap_or_else(|| item.book_id.to_string());
    let heading = if same_book {
        String::new()
    } else {
        ["\n## ", name.as_str(), "\n\n"].concat()
    };
    [heading, bullet(item)].concat()
}

fn bullet(item: &Exported) -> String {
    let highlight = &item.highlight;
    let exact = highlight
        .anchor
        .pointer("/quote/exact")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .replace('\n', " ");
    let note: String = highlight
        .note
        .as_deref()
        .unwrap_or_default()
        .lines()
        .map(|text| ["  > ", text, "\n"].concat())
        .collect();
    [
        "- [",
        highlight.color.as_str(),
        "] \"",
        exact.as_str(),
        "\"\n",
        note.as_str(),
    ]
    .concat()
}
