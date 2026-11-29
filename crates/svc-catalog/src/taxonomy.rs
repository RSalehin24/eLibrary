//! The series, categories and publisher of a version, which the intake does not write: the
//! operator sets them through the metadata edit (`series`, `categories`, `publisher`). Each is
//! kept as an override, so a later import carries it to the new version. Stored values are JSON
//! (`series`: `[{name, ordinal}]`, `categories`: `[name]`, `publisher`: `name` or `null`), compared
//! by canonical order so the same set in another order is no change.

use domain_text::{DisplayText, ExactKey};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::reply::Failure;

const MAX_NAME: usize = 300;
const MAX_SERIES: usize = 10;
const MAX_CATEGORIES: usize = 20;
const MAX_ORDINAL: usize = 12;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SeriesBody {
    name: String,
    ordinal: Option<String>,
}

/// A name as stored: display-normalized, 1 to 300 characters, with a non-empty key.
fn name(raw: &str, field: &'static str) -> Result<String, Failure> {
    let shown = DisplayText::new(raw.trim());
    let chars = shown.as_str().chars().count();
    let fine = (1..=MAX_NAME).contains(&chars)
        && !shown.as_str().chars().any(char::is_control)
        && !ExactKey::new(shown.as_str()).as_str().is_empty();
    fine.then(|| shown.as_str().to_owned())
        .ok_or(Failure::Invalid(field))
}

/// Digits with at most one decimal point.
fn ordinal(raw: &str) -> bool {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    raw.len() <= MAX_ORDINAL && digits(whole) && digits(fraction)
}

fn distinct(names: &[String]) -> bool {
    let keys: std::collections::BTreeSet<String> = names
        .iter()
        .map(|n| ExactKey::new(n).as_str().to_owned())
        .collect();
    keys.len() == names.len()
}

/// One series entry: its name and its number, when it has one.
fn entry(body: SeriesBody) -> Result<(String, Option<String>), Failure> {
    let series = name(&body.name, "series")?;
    let number = body.ordinal.filter(|o| !o.is_empty());
    let fine = number.as_deref().is_none_or(ordinal);
    fine.then_some((series, number))
        .ok_or(Failure::Invalid("series"))
}

/// The series of a patch as canonical JSON, checked.
pub(crate) fn series_of(raw: Vec<SeriesBody>) -> Result<Value, Failure> {
    if raw.len() > MAX_SERIES {
        return Err(Failure::Invalid("series"));
    }
    let mut items = raw.into_iter().map(entry).collect::<Result<Vec<_>, _>>()?;
    let names: Vec<String> = items.iter().map(|(n, _)| n.clone()).collect();
    if !distinct(&names) {
        return Err(Failure::Invalid("series"));
    }
    items.sort();
    let shown = items
        .into_iter()
        .map(|(n, o)| json!({"name": n, "ordinal": o}));
    Ok(Value::Array(shown.collect()))
}

/// The categories of a patch as canonical JSON, checked.
pub(crate) fn categories_of(raw: &[String]) -> Result<Value, Failure> {
    if raw.len() > MAX_CATEGORIES {
        return Err(Failure::Invalid("categories"));
    }
    let mut names = raw
        .iter()
        .map(|n| name(n, "categories"))
        .collect::<Result<Vec<_>, _>>()?;
    if !distinct(&names) {
        return Err(Failure::Invalid("categories"));
    }
    names.sort();
    Ok(json!(names))
}

/// The publisher name, checked.
pub(crate) fn publisher_of(raw: &str) -> Result<String, Failure> {
    name(raw, "publisher")
}

/// The version's series, categories and publisher, in that order.
pub(crate) async fn current(
    conn: &mut PgConnection,
    version: Uuid,
) -> Result<[Value; 3], sqlx::Error> {
    let series: Vec<(String, Option<String>)> = sqlx::query_as(
        "select s.name, vs.ordinal::text from version_series vs join series s on s.id = vs.series_id
          where vs.version_id = $1 order by s.name",
    )
    .bind(version)
    .fetch_all(&mut *conn)
    .await?;
    let categories: Vec<String> = sqlx::query_scalar(
        "select c.name from version_categories vc join categories c on c.id = vc.category_id
          where vc.version_id = $1 order by c.name",
    )
    .bind(version)
    .fetch_all(&mut *conn)
    .await?;
    let publisher: Option<String> = sqlx::query_scalar(
        "select a.display_name from book_versions v join agents a on a.id = v.publisher_agent_id
          where v.id = $1",
    )
    .bind(version)
    .fetch_optional(conn)
    .await?;
    let shown: Vec<Value> = series
        .into_iter()
        .map(|(n, o)| json!({"name": n, "ordinal": o.map(|text| trim_zero(&text))}))
        .collect();
    Ok([Value::Array(shown), json!(categories), json!(publisher)])
}

/// `1.0000` and `1` are the same ordinal; numeric text drops trailing zeros.
fn trim_zero(text: &str) -> String {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let joined = format!("{whole}.{}", fraction.trim_end_matches('0'));
    joined.trim_end_matches('.').to_owned()
}

/// Writes one field's stored value (`series`, `categories` or `publisher`) to the version.
pub(crate) async fn write(
    conn: &mut PgConnection,
    version: Uuid,
    (field, value): (&str, &Value),
) -> Result<(), sqlx::Error> {
    match field {
        "series" => write_series(conn, version, value).await,
        "categories" => write_categories(conn, version, value).await,
        "publisher" => write_publisher(conn, version, value).await,
        _ => Ok(()),
    }
}

async fn write_series(
    conn: &mut PgConnection,
    version: Uuid,
    value: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from version_series where version_id = $1")
        .bind(version)
        .execute(&mut *conn)
        .await?;
    for entry in value.as_array().into_iter().flatten() {
        let series = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let key = ExactKey::new(series);
        let id: Uuid = sqlx::query_scalar(
            "insert into series (id, name, exact_key) values ($1, $2, $3)
             on conflict (exact_key) do update set exact_key = excluded.exact_key returning id",
        )
        .bind(Uuid::now_v7())
        .bind(series)
        .bind(key.as_str())
        .fetch_one(&mut *conn)
        .await?;
        let number = entry.get("ordinal").and_then(Value::as_str);
        sqlx::query("insert into version_series (version_id, series_id, ordinal) values ($1, $2, $3::numeric)")
            .bind(version)
            .bind(id)
            .bind(number)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

async fn write_categories(
    conn: &mut PgConnection,
    version: Uuid,
    value: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from version_categories where version_id = $1")
        .bind(version)
        .execute(&mut *conn)
        .await?;
    for category in value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let id = category_id(conn, category).await?;
        sqlx::query("insert into version_categories (version_id, category_id) values ($1, $2) on conflict do nothing")
            .bind(version)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// The top-level category with this name's key, created when there is none.
async fn category_id(conn: &mut PgConnection, category: &str) -> Result<Uuid, sqlx::Error> {
    let key = ExactKey::new(category);
    let found: Option<Uuid> =
        sqlx::query_scalar("select id from categories where exact_key = $1 and parent_id is null")
            .bind(key.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    if let Some(id) = found {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query("insert into categories (id, name, exact_key) values ($1, $2, $3)")
        .bind(id)
        .bind(category)
        .bind(key.as_str())
        .execute(conn)
        .await?;
    Ok(id)
}

async fn write_publisher(
    conn: &mut PgConnection,
    version: Uuid,
    value: &Value,
) -> Result<(), sqlx::Error> {
    let agent = match value.as_str() {
        Some(publisher) => Some(organization(conn, publisher).await?),
        None => None,
    };
    sqlx::query("update book_versions set publisher_agent_id = $2 where id = $1")
        .bind(version)
        .bind(agent)
        .execute(conn)
        .await
        .map(drop)
}

/// The active organization with this name's key, created when there is none.
async fn organization(conn: &mut PgConnection, name: &str) -> Result<Uuid, sqlx::Error> {
    let key = ExactKey::new(name);
    let found: Option<Uuid> = sqlx::query_scalar(
        "select id from agents where exact_key = $1 and kind = 'organization' and merged_into is null
          order by id limit 1",
    )
    .bind(key.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(id) = found {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query("insert into agents (id, kind, display_name, exact_key) values ($1, 'organization', $2, $3)")
        .bind(id)
        .bind(name)
        .bind(key.as_str())
        .execute(conn)
        .await?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_are_checked_and_ordered() {
        let body = |name: &str, ordinal: Option<&str>| SeriesBody {
            name: name.to_owned(),
            ordinal: ordinal.map(str::to_owned),
        };
        let ok = series_of(vec![body("খ", Some("2")), body("ক", None)]);
        assert_eq!(
            ok.ok(),
            Some(json!([{"name": "ক", "ordinal": null}, {"name": "খ", "ordinal": "2"}]))
        );
        assert!(series_of(vec![body("ক", Some("x"))]).is_err());
        assert!(series_of(vec![body("ক", None), body("ক", None)]).is_err());
        assert!(series_of(vec![body("?!", None)]).is_err());
    }

    #[test]
    fn categories_are_distinct_and_sorted() {
        let names = vec!["খ".to_owned(), "ক".to_owned()];
        assert_eq!(categories_of(&names).ok(), Some(json!(["ক", "খ"])));
        assert!(categories_of(&["ক".to_owned(), "ক".to_owned()]).is_err());
        assert!(categories_of(&[String::new()]).is_err());
    }

    #[test]
    fn numeric_ordinals_drop_trailing_zeros() {
        assert_eq!(trim_zero("1.0000"), "1");
        assert_eq!(trim_zero("2.50"), "2.5");
        assert_eq!(trim_zero("3"), "3");
        assert!(ordinal("12.5") && !ordinal("1.2.3") && !ordinal("-1") && !ordinal(""));
    }
}
