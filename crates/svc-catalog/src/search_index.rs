//! Writes `search_docs` (catalog search design, "Data flow"): one row per visible book, built
//! from the public document only (title, subtitle, contributor names and aliases, summary). It
//! runs in the transaction that changes what is visible, so a book is searchable exactly when it
//! is visible. Preview text is never an input.

use domain_text::{BengaliCollator, ExactKey, FuzzyKey, NORMALIZER_VERSION};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

/// The text of one book that search reads.
struct Source {
    version_id: Uuid,
    title: String,
    subtitle: Option<String>,
    language: String,
    summary: Option<String>,
    publisher: Option<Uuid>,
    published_at: sqlx::types::time::OffsetDateTime,
}

async fn visible(conn: &mut PgConnection, book: Uuid) -> Result<Option<Source>, sqlx::Error> {
    let row = sqlx::query(
        "select version_id, title, subtitle, language, summary, publisher_agent_id, published_at
           from visible_books where book_id = $1",
    )
    .bind(book)
    .fetch_optional(conn)
    .await?;
    row.map(|row| {
        Ok(Source {
            version_id: row.try_get("version_id")?,
            title: row.try_get("title")?,
            subtitle: row.try_get("subtitle")?,
            language: row.try_get("language")?,
            summary: row.try_get("summary")?,
            publisher: row.try_get("publisher_agent_id")?,
            published_at: row.try_get("published_at")?,
        })
    })
    .transpose()
}

/// Contributor names and the aliases of their agents, all roles.
async fn names(conn: &mut PgConnection, version: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select coalesce(a.display_name, c.raw_name) from credits c
           left join agents a on a.id = c.agent_id where c.version_id = $1
         union
         select al.alias from credits c join agent_aliases al on al.agent_id = c.agent_id
          where c.version_id = $1",
    )
    .bind(version)
    .fetch_all(conn)
    .await
}

/// The terms of a text under the exact key and under the loose key.
fn keys(text: &str) -> (String, String) {
    (
        ExactKey::new(text).as_str().to_owned(),
        FuzzyKey::new(text).as_str().to_owned(),
    )
}

const INSERT: &str = "insert into search_docs
    (book_id, version_id, doc, loose_doc, title_exact_key, title_sort, language, published_at,
     normalizer_version, writers, translators, editors, publishers, series_ids, category_ids, compilers)
 values ($1, $2,
    setweight(to_tsvector('simple', $3), 'A') || setweight(to_tsvector('simple', $4), 'A')
      || setweight(to_tsvector('simple', $5), 'B') || setweight(to_tsvector('simple', $6), 'D'),
    setweight(to_tsvector('simple', $7), 'A') || setweight(to_tsvector('simple', $8), 'A')
      || setweight(to_tsvector('simple', $9), 'B') || setweight(to_tsvector('simple', $10), 'D'),
    $3, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)";

/// The ids a filter can match, by facet.
#[derive(Default)]
struct Facets {
    writers: Vec<Uuid>,
    translators: Vec<Uuid>,
    editors: Vec<Uuid>,
    compilers: Vec<Uuid>,
    publishers: Vec<Uuid>,
    series: Vec<Uuid>,
    categories: Vec<Uuid>,
}

async fn credit_ids(
    conn: &mut PgConnection,
    version: Uuid,
) -> Result<Vec<(String, Uuid)>, sqlx::Error> {
    sqlx::query_as(
        "select c.role, coalesce(a.merged_into, c.agent_id) from credits c
           join agents a on a.id = c.agent_id where c.version_id = $1 and c.agent_id is not null",
    )
    .bind(version)
    .fetch_all(conn)
    .await
}

fn with_role(credits: &[(String, Uuid)], role: &str) -> Vec<Uuid> {
    let named = credits.iter().filter(|(r, _)| r == role);
    named.map(|(_, id)| *id).collect()
}

async fn facets_of(conn: &mut PgConnection, source: &Source) -> Result<Facets, sqlx::Error> {
    let credits = credit_ids(conn, source.version_id).await?;
    let series = sqlx::query_scalar("select series_id from version_series where version_id = $1")
        .bind(source.version_id)
        .fetch_all(&mut *conn)
        .await?;
    let categories =
        sqlx::query_scalar("select category_id from version_categories where version_id = $1")
            .bind(source.version_id)
            .fetch_all(conn)
            .await?;
    Ok(Facets {
        writers: with_role(&credits, "writer"),
        translators: with_role(&credits, "translator"),
        editors: with_role(&credits, "editor"),
        compilers: with_role(&credits, "compiler"),
        publishers: source
            .publisher
            .into_iter()
            .chain(with_role(&credits, "publisher"))
            .collect(),
        series,
        categories,
    })
}

/// The keys of each field: exact and loose.
struct Terms {
    title: (String, String),
    subtitle: (String, String),
    people: (String, String),
    summary: (String, String),
}

fn terms_of(source: &Source, names: &str) -> Terms {
    Terms {
        title: keys(&source.title),
        subtitle: keys(source.subtitle.as_deref().unwrap_or_default()),
        people: keys(names),
        summary: keys(source.summary.as_deref().unwrap_or_default()),
    }
}

/// The Bengali collation key of the title, or its exact key when the collator is unavailable.
fn sort_key(title: &str, fallback: &str) -> Vec<u8> {
    BengaliCollator::new().map_or_else(
        |_| fallback.as_bytes().to_vec(),
        |collator| collator.sort_key(title).as_bytes().to_vec(),
    )
}

async fn insert(
    conn: &mut PgConnection,
    (book, source): (Uuid, &Source),
    (terms, facets): (&Terms, &Facets),
) -> Result<(), sqlx::Error> {
    sqlx::query(INSERT)
        .bind(book)
        .bind(source.version_id)
        .bind(&terms.title.0)
        .bind(&terms.subtitle.0)
        .bind(&terms.people.0)
        .bind(&terms.summary.0)
        .bind(&terms.title.1)
        .bind(&terms.subtitle.1)
        .bind(&terms.people.1)
        .bind(&terms.summary.1)
        .bind(sort_key(&source.title, &terms.title.0))
        .bind(&source.language)
        .bind(source.published_at)
        .bind(i32::try_from(NORMALIZER_VERSION).unwrap_or(1))
        .bind(&facets.writers)
        .bind(&facets.translators)
        .bind(&facets.editors)
        .bind(&facets.publishers)
        .bind(&facets.series)
        .bind(&facets.categories)
        .bind(&facets.compilers)
        .execute(conn)
        .await?;
    Ok(())
}

/// Makes the book's row equal to what is public now: replaced when it is visible, removed when
/// it is not.
///
/// # Errors
/// On a database error.
pub(crate) async fn reindex(conn: &mut PgConnection, book: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("delete from search_docs where book_id = $1")
        .bind(book)
        .execute(&mut *conn)
        .await?;
    let Some(source) = visible(conn, book).await? else {
        return Ok(());
    };
    let names = names(conn, source.version_id).await?.join(" ");
    let terms = terms_of(&source, &names);
    let facets = facets_of(conn, &source).await?;
    insert(conn, (book, &source), (&terms, &facets)).await
}

/// Books whose row is missing, points at another version or was made with another normalizer,
/// plus rows of books that are no longer visible.
async fn drift(conn: &mut PgConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "select (select count(*) from visible_books v
                   left join search_docs d on d.book_id = v.book_id
                    and d.version_id = v.version_id and d.normalizer_version = $1
                  where d.book_id is null)
              + (select count(*) from search_docs d
                  where d.book_id not in (select book_id from visible_books))",
    )
    .bind(i32::try_from(NORMALIZER_VERSION).unwrap_or(1))
    .fetch_one(conn)
    .await
}

/// Rebuilds the index when it has drifted from what is visible (the reconciler of the design,
/// run at startup); returns how many rows it wrote, 0 when it was equal.
///
/// # Errors
/// On a database error.
pub async fn reconcile(conn: &mut PgConnection) -> Result<u64, sqlx::Error> {
    if drift(conn).await? == 0 {
        return Ok(0);
    }
    rebuild(conn).await
}

/// Rebuilds every row (the `rebuild` of the design): after a normalizer change or drift.
///
/// # Errors
/// On a database error.
pub async fn rebuild(conn: &mut PgConnection) -> Result<u64, sqlx::Error> {
    sqlx::query("delete from search_docs where book_id not in (select book_id from visible_books)")
        .execute(&mut *conn)
        .await?;
    let books: Vec<Uuid> = sqlx::query_scalar("select book_id from visible_books order by book_id")
        .fetch_all(&mut *conn)
        .await?;
    for book in &books {
        reindex(conn, *book).await?;
    }
    Ok(books.len() as u64)
}
