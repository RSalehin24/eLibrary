//! Curated documents and review items against a real Postgres (gate Q4).

use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::curated_store::{Finding, NewDocument, StoreError, Stored, store};
use svc_ingestion::requests::{NewRequest, Source, create};
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn at() -> Result<Instant, Failure> {
    Instant::from_unix_seconds(1_800_000_000).ok_or_else(|| "time".into())
}

async fn request(pool: &PgPool) -> Result<Uuid, Failure> {
    let id = Uuid::from_u128(1);
    let new = NewRequest {
        id,
        source: Source::Url,
        url_key: "https://s/a".to_owned(),
        origin: "operator",
        requested_by: "user:1".to_owned(),
        intent: "create",
        book_id: Uuid::from_u128(1000),
        parent_request_id: None,
        edition_label: None,
        target_book_id: None,
        scrape_job: (Uuid::from_u128(2000), 3),
    };
    let mut conn = pool.acquire().await?;
    create(&mut conn, at()?, &new).await?;
    Ok(id)
}

fn finding(code: &str, kind: &str, subject: &str) -> Finding {
    Finding {
        code: code.to_owned(),
        kind: kind.to_owned(),
        subject: subject.to_owned(),
    }
}

fn next_id() -> impl Fn() -> Uuid + Sync {
    let counter = std::sync::atomic::AtomicU64::new(5000);
    move || {
        Uuid::from_u128(u128::from(
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ))
    }
}

fn document<'a>(
    (id, request): (u128, Uuid),
    (hash, findings): (&'a str, &'a [Finding]),
) -> Result<NewDocument<'a>, Failure> {
    Ok(NewDocument {
        id: Uuid::from_u128(id),
        request_id: request,
        path: "docs/1/1.json",
        hash,
        ruleset_hash: HASH_B,
        status: if findings.is_empty() {
            "ready"
        } else {
            "needs_review"
        },
        findings,
        at: at()?,
    })
}

async fn count(pool: &PgPool, table: &str) -> Result<i64, Failure> {
    let sql = match table {
        "curated_documents" => "select count(*) from curated_documents",
        _ => "select count(*) from review_items",
    };
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_document_and_one_review_item_per_kind_are_stored() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let request = request(&pool).await?;
    let findings = [
        finding("source.locked", "LockedSource", "/lessons/b/"),
        finding("source.locked", "LockedSource", "/lessons/c/"),
        finding("entity.no_author", "LowConfidenceEntity", ""),
    ];
    let stored = store(
        &pool,
        &document((10, request), (HASH_A, &findings))?,
        &next_id(),
    )
    .await?;
    assert_eq!(
        stored,
        Stored::Created {
            version_no: 1,
            id: Uuid::from_u128(10)
        }
    );
    assert_eq!(count(&pool, "review_items").await?, 2);
    let locked: serde_json::Value =
        sqlx::query_scalar("select payload from review_items where kind = 'LockedSource'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(locked.as_array().map(Vec::len), Some(2));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_same_hash_twice_writes_nothing_more() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let request = request(&pool).await?;
    let findings = [finding("book.no_title", "LowConfidenceEntity", "")];
    let ids = next_id();
    store(&pool, &document((10, request), (HASH_A, &findings))?, &ids).await?;
    let again = store(&pool, &document((11, request), (HASH_A, &findings))?, &ids).await?;
    assert_eq!(
        again,
        Stored::Existing {
            version_no: 1,
            id: Uuid::from_u128(10)
        }
    );
    assert_eq!(count(&pool, "curated_documents").await?, 1);
    assert_eq!(count(&pool, "review_items").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_changed_document_is_the_next_version() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let request = request(&pool).await?;
    let ids = next_id();
    store(&pool, &document((10, request), (HASH_A, &[]))?, &ids).await?;
    let second = store(&pool, &document((11, request), (HASH_B, &[]))?, &ids).await?;
    assert_eq!(
        second,
        Stored::Created {
            version_no: 2,
            id: Uuid::from_u128(11)
        }
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_stored_document_cannot_be_changed() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let request = request(&pool).await?;
    store(&pool, &document((10, request), (HASH_A, &[]))?, &next_id()).await?;
    let changed = sqlx::query("update curated_documents set doc_hash = $1")
        .bind(HASH_B)
        .execute(&pool)
        .await;
    assert!(changed.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_unknown_request_is_refused() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let nobody = Uuid::from_u128(99);
    let err = store(&pool, &document((10, nobody), (HASH_A, &[]))?, &next_id()).await;
    assert!(matches!(err, Err(StoreError::NoRequest)));
    Ok(())
}
