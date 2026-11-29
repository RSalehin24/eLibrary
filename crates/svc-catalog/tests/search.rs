//! Public search end to end against a real Postgres (catalog search design): the index is written
//! by the publish transaction, the query uses the same normalizer, order is total and paged by a
//! keyset. Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_catalog::search_index::reconcile;
use tower::ServiceExt;

mod common;

use common::{BOOK, Failure, OTHER_BOOK, at, number, parts, publish, staged_build};

async fn app() -> Result<(Router, PgPool), Failure> {
    let parts = parts().await?;
    assert!(parts.dir.is_dir());
    Ok((parts.app, parts.stores.pool))
}

/// Publishes `book` with this title, writer and summary under `slug`.
async fn add(
    app: &Router,
    book: &str,
    (slug, title, writer, summary): (&str, &str, &str, &str),
) -> Result<(), Failure> {
    let mut body = staged_build(app, book, slug).await?;
    let fields = [
        ("slug", json!(slug)),
        ("title", json!(title)),
        ("summary", json!(summary)),
        ("credits", json!([{"role": "writer", "name": writer}])),
    ];
    for (name, value) in fields {
        body.as_object_mut()
            .map(|map| map.insert(name.to_owned(), value));
    }
    let (status, answer) = publish(app, book, &body).await?;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    assert_eq!(
        (number(&answer, "/version_no"), at(&answer, "/state")),
        (Some(1), Some("published"))
    );
    Ok(())
}

async fn get(app: &Router, query: &str) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .uri(format!("/api/catalog/books?{query}"))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn slugs(page: &Value) -> Vec<String> {
    let items = page.get("items").and_then(Value::as_array);
    let all = items.into_iter().flatten();
    all.filter_map(|i| i.get("slug").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

async fn two_books(app: &Router) -> Result<(), Failure> {
    add(
        app,
        BOOK,
        (
            "pather-panchali",
            "পথের পাঁচালী",
            "বিভূতিভূষণ বন্দ্যোপাধ্যায়",
            "A village childhood.",
        ),
    )
    .await?;
    add(
        app,
        OTHER_BOOK,
        (
            "other",
            "অন্য বই",
            "অন্য লেখক",
            "A story set on the road: পথের গল্প",
        ),
    )
    .await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_published_book_is_found_by_title_prefix_writer_and_summary() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    two_books(&app).await?;
    let rows: i64 = sqlx::query_scalar("select count(*) from search_docs")
        .fetch_one(&pool)
        .await?;
    assert_eq!(rows, 2, "written by the publish transaction");
    let by_prefix = get(&app, "q=%E0%A6%AA%E0%A6%A5").await?;
    assert_eq!(by_prefix.0, StatusCode::OK);
    assert!(slugs(&by_prefix.1).contains(&"pather-panchali".to_owned()));
    let by_writer = get(
        &app,
        "q=%E0%A6%AC%E0%A6%BF%E0%A6%AD%E0%A7%82%E0%A6%A4%E0%A6%BF",
    )
    .await?;
    assert_eq!(slugs(&by_writer.1), ["pather-panchali"]);
    let by_summary = get(&app, "q=village").await?;
    assert_eq!(slugs(&by_summary.1), ["pather-panchali"]);
    let none = get(&app, "q=zzzz").await?;
    assert_eq!(slugs(&none.1), Vec::<String>::new());
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_title_hit_outranks_a_summary_hit_and_loose_spelling_still_matches() -> Result<(), Failure>
{
    let (app, _pool) = app().await?;
    two_books(&app).await?;
    let ranked = get(&app, "q=%E0%A6%AA%E0%A6%A5%E0%A7%87%E0%A6%B0").await?;
    assert_eq!(
        slugs(&ranked.1),
        ["pather-panchali", "other"],
        "title A beats summary D"
    );
    // পথের পাঁচালি with the short vowel sign is a spelling variant of পাঁচালী.
    let variant = get(&app, "q=%E0%A6%AA%E0%A6%A5%E0%A7%87%E0%A6%B0+%E0%A6%AA%E0%A6%BE%E0%A6%81%E0%A6%9A%E0%A6%BE%E0%A6%B2%E0%A6%BF").await?;
    assert_eq!(slugs(&variant.1), ["pather-panchali"]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn pages_follow_the_keyset_without_repeats() -> Result<(), Failure> {
    let (app, _pool) = app().await?;
    two_books(&app).await?;
    let first = get(&app, "q=%E0%A6%AA%E0%A6%A5&limit=1").await?;
    assert_eq!(slugs(&first.1).len(), 1);
    let next = first.1.get("next").and_then(Value::as_str).ok_or("next")?;
    let second = get(&app, &format!("q=%E0%A6%AA%E0%A6%A5&limit=1&after={next}")).await?;
    assert_eq!(slugs(&second.1).len(), 1);
    assert_ne!(slugs(&first.1), slugs(&second.1));
    assert_eq!(second.1.get("next"), Some(&Value::Null));
    Ok(())
}

async fn futures_all(app: &Router, queries: &[&str]) -> Result<Vec<StatusCode>, Failure> {
    let mut statuses = Vec::new();
    for query in queries {
        statuses.push(get(app, query).await?.0);
    }
    Ok(statuses)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_queries_are_refused() -> Result<(), Failure> {
    let (app, _pool) = app().await?;
    let bad = [
        "q=",
        "q=%3F%21",
        "q=a&sort=nope",
        "sort=relevance",
        "q=a&after=1-x",
        "q=%ZZ",
    ];
    let statuses = futures_all(&app, &bad).await?;
    assert!(
        statuses
            .iter()
            .all(|s| *s == StatusCode::UNPROCESSABLE_ENTITY),
        "{statuses:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_reconciler_restores_a_drifted_index_and_drops_a_hidden_book() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    two_books(&app).await?;
    let mut conn = pool.acquire().await?;
    assert_eq!(reconcile(&mut conn).await?, 0, "equal: nothing written");
    sqlx::query("delete from search_docs")
        .execute(&mut *conn)
        .await?;
    assert_eq!(reconcile(&mut conn).await?, 2);
    sqlx::query(
        "update books set deleted_at = now(), deleted_by = gen_random_uuid() where slug = 'other'",
    )
    .execute(&mut *conn)
    .await?;
    assert_eq!(reconcile(&mut conn).await?, 1, "a hidden book has no row");
    let rows: i64 = sqlx::query_scalar("select count(*) from search_docs")
        .fetch_one(&mut *conn)
        .await?;
    assert_eq!(rows, 1);
    Ok(())
}

async fn writer_id(pool: &PgPool, name: &str) -> Result<String, Failure> {
    let id: uuid::Uuid = sqlx::query_scalar("select id from agents where display_name = $1")
        .bind(name)
        .fetch_one(pool)
        .await?;
    Ok(id.to_string())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn facets_filter_the_newest_list_and_a_search_alike() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    two_books(&app).await?;
    let first = writer_id(&pool, "বিভূতিভূষণ বন্দ্যোপাধ্যায়").await?;
    let second = writer_id(&pool, "অন্য লেখক").await?;
    let only = get(&app, &format!("writer={first}")).await?;
    assert_eq!(slugs(&only.1), ["pather-panchali"]);
    let both = get(&app, &format!("writer={first}&writer={second}")).await?;
    assert_eq!(
        slugs(&both.1).len(),
        2,
        "values of one facet are alternatives"
    );
    let searched = get(&app, &format!("q=%E0%A6%AA%E0%A6%A5&writer={second}")).await?;
    assert_eq!(slugs(&searched.1), ["other"]);
    let none = get(&app, &format!("writer={first}&language=en")).await?;
    assert_eq!(
        slugs(&none.1),
        Vec::<String>::new(),
        "different facets must all hold"
    );
    let by_language = get(&app, "language=bn").await?;
    assert_eq!(slugs(&by_language.1).len(), 2);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_facet_values_are_refused() -> Result<(), Failure> {
    let (app, _pool) = app().await?;
    let answers = futures_all(&app, &["writer=x", "language=fr", "category=", "series=1"]).await?;
    assert!(
        answers
            .iter()
            .all(|s| *s == StatusCode::UNPROCESSABLE_ENTITY),
        "{answers:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn title_sort_follows_the_bengali_collation_with_or_without_a_query() -> Result<(), Failure> {
    let (app, _pool) = app().await?;
    two_books(&app).await?;
    // অন্য বই sorts before পথের পাঁচালী in the Bengali alphabet.
    let all = get(&app, "sort=title").await?;
    assert_eq!(slugs(&all.1), ["other", "pather-panchali"]);
    let searched = get(&app, "q=%E0%A6%AA%E0%A6%A5&sort=title").await?;
    assert_eq!(slugs(&searched.1), ["other", "pather-panchali"]);
    let first = get(&app, "sort=title&limit=1").await?;
    let next = first.1.get("next").and_then(Value::as_str).ok_or("next")?;
    let second = get(&app, &format!("sort=title&limit=1&after={next}")).await?;
    assert_eq!(slugs(&second.1), ["pather-panchali"]);
    assert_eq!(second.1.get("next"), Some(&Value::Null));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn recent_with_a_query_orders_by_publication_and_cursors_do_not_cross_sorts()
-> Result<(), Failure> {
    let (app, pool) = app().await?;
    two_books(&app).await?;
    sqlx::query(
        "update search_docs set published_at = now() - interval '1 day' where book_id = $1::uuid",
    )
    .bind(BOOK)
    .execute(&pool)
    .await?;
    let recent = get(&app, "q=%E0%A6%AA%E0%A6%A5&sort=recent").await?;
    assert_eq!(slugs(&recent.1), ["other", "pather-panchali"]);
    let first = get(&app, "q=%E0%A6%AA%E0%A6%A5&sort=recent&limit=1").await?;
    let next = first.1.get("next").and_then(Value::as_str).ok_or("next")?;
    let wrong = get(
        &app,
        &format!("q=%E0%A6%AA%E0%A6%A5&sort=title&limit=1&after={next}"),
    )
    .await?;
    assert_eq!(
        wrong.0,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a recent cursor is not a title cursor"
    );
    let right = get(
        &app,
        &format!("q=%E0%A6%AA%E0%A6%A5&sort=recent&limit=1&after={next}"),
    )
    .await?;
    assert_eq!(slugs(&right.1), ["pather-panchali"]);
    Ok(())
}

fn names(page: &Value) -> Vec<(String, i64)> {
    let items = page.get("items").and_then(Value::as_array);
    let all = items.into_iter().flatten();
    all.filter_map(|i| {
        let name = i.get("name").and_then(Value::as_str)?;
        Some((name.to_owned(), i.get("count").and_then(Value::as_i64)?))
    })
    .collect()
}

async fn browse(app: &Router, path: &str) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .uri(format!("/api/catalog/browse/{path}"))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_facet_index_counts_visible_books_and_pages_by_keyset() -> Result<(), Failure> {
    let (app, _pool) = app().await?;
    two_books(&app).await?;
    let all = browse(&app, "writers").await?;
    assert_eq!(all.0, StatusCode::OK);
    let counts = names(&all.1);
    assert_eq!(counts.len(), 2);
    assert!(counts.iter().all(|(_, count)| *count == 1));
    let first = browse(&app, "writers?limit=1").await?;
    let next = first.1.get("next").and_then(Value::as_str).ok_or("next")?;
    let second = browse(&app, &format!("writers?limit=1&after={next}")).await?;
    assert_eq!(names(&second.1).len(), 1);
    assert_ne!(names(&first.1), names(&second.1));
    assert_eq!(second.1.get("next"), Some(&Value::Null));
    assert_eq!(names(&browse(&app, "translators").await?.1).len(), 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_books_of_one_value_equal_the_filtered_list_and_unknowns_are_404() -> Result<(), Failure>
{
    let (app, pool) = app().await?;
    two_books(&app).await?;
    let writer = writer_id(&pool, "অন্য লেখক").await?;
    let books = browse(&app, &format!("writers/{writer}")).await?;
    assert_eq!(books.0, StatusCode::OK);
    assert_eq!(slugs(&books.1), ["other"]);
    assert_eq!(
        slugs(&get(&app, &format!("writer={writer}")).await?.1),
        ["other"]
    );
    let unknown_facet = browse(&app, "readers").await?;
    assert_eq!(unknown_facet.0, StatusCode::NOT_FOUND);
    let unknown_id = browse(&app, "writers/00000000-0000-7000-8000-000000000999").await?;
    assert_eq!(unknown_id.0, StatusCode::NOT_FOUND);
    let bad_id = browse(&app, "writers/x").await?;
    assert_eq!(bad_id.0, StatusCode::NOT_FOUND);
    let bad = browse(&app, "writers?sort=title").await?;
    assert_eq!(bad.0, StatusCode::UNPROCESSABLE_ENTITY);
    Ok(())
}
