//! The catalog facts for duplicate matching (`POST /internal/books/match`, ingestion domain model
//! section 9, D-92): every book whose title has the probe's exact key, then those with only the
//! same loose key (near matches), each with its keys and the evidence of what agrees. Catalog
//! never classifies or merges; ingestion applies the decision table to these facts.

use std::collections::{BTreeMap, BTreeSet};

use domain_text::{ExactKey, FuzzyKey, NORMALIZER_VERSION};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::blobs::BlobId;

/// At most this many candidates in one reply, exact title matches first.
pub(crate) const MAX_CANDIDATES: usize = 50;
/// One list in the probe: the credit limit of intake.
const MAX_NAMES: usize = 100;
/// A key is the exact key of a title (500 characters) or a name (300); the normalizer can grow
/// text (compatibility forms), so the bound is generous.
const MAX_KEY_CHARS: usize = 2_000;

/// The request body as sent; unknown fields are refused.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MatchBody {
    exact_key: String,
    #[serde(default)]
    authors: Vec<String>,
    #[serde(default)]
    translators: Vec<String>,
    category: Option<String>,
    edition: Option<EditionBody>,
    /// The request's canonical source key (SHA-256 hex): rule 1, source identity.
    source_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EditionBody {
    publisher: Option<String>,
    label: Option<String>,
}

/// An edition as publisher and label keys; both absent is an edition too ("both absent").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Edition {
    publisher: Option<String>,
    label: Option<String>,
}

/// A checked probe: every key is already an exact key of the shared normalizer.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    title: String,
    loose: String,
    authors: BTreeSet<String>,
    translators: BTreeSet<String>,
    category: Option<String>,
    edition: Edition,
    source: Option<BlobId>,
}

impl Probe {
    /// The probe, or the first field that is not a normalized key. A key that the normalizer
    /// would change means ingestion and catalog disagree on the normalizer, so it is refused
    /// rather than matched loosely.
    pub(crate) fn parse(body: MatchBody) -> Result<Self, &'static str> {
        let title = key(&body.exact_key).ok_or("exact_key")?;
        Ok(Self {
            loose: FuzzyKey::new(&title).as_str().to_owned(),
            title,
            authors: keys(&body.authors).ok_or("authors")?,
            translators: keys(&body.translators).ok_or("translators")?,
            category: optional_key(body.category.as_deref(), "category")?,
            edition: edition(body.edition)?,
            source: body
                .source_key
                .map(|text| BlobId::parse(&text).ok_or("source_key"))
                .transpose()?,
        })
    }
}

fn key(text: &str) -> Option<String> {
    let normal = ExactKey::new(text);
    let fits = (1..=MAX_KEY_CHARS).contains(&text.chars().count());
    (fits && normal.as_str() == text).then(|| text.to_owned())
}

/// `None` stays absent; a present value must be a key, or `field` is refused.
fn optional_key(text: Option<&str>, field: &'static str) -> Result<Option<String>, &'static str> {
    text.map(|text| key(text).ok_or(field)).transpose()
}

fn keys(list: &[String]) -> Option<BTreeSet<String>> {
    (list.len() <= MAX_NAMES).then_some(())?;
    list.iter().map(String::as_str).map(key).collect()
}

/// An absent edition is the edition with neither publisher nor label.
fn edition(body: Option<EditionBody>) -> Result<Edition, &'static str> {
    let Some(body) = body else {
        return Ok(Edition::default());
    };
    Ok(Edition {
        publisher: optional_key(body.publisher.as_deref(), "edition")?,
        label: optional_key(body.label.as_deref(), "edition")?,
    })
}

/// What a candidate shares with the probe; facts only, the class is ingestion's decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Evidence {
    /// `exact`: the same title key; `loose`: only the same loose key.
    title: &'static str,
    shared_authors: Vec<String>,
    /// The probe's category is one of the candidate's; `false` when the probe has none.
    category_shared: bool,
    /// Publisher and label keys are equal, absent counting as a value.
    same_edition: bool,
    /// The translator sets are equal (D-92: a different translation is a different book).
    same_translators: bool,
}

/// One catalog book as matching sees it: its current version, or its latest when it has no
/// published one (an unpublished or deleted book is still a candidate, rule 5).
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Candidate {
    book_id: Uuid,
    slug: String,
    version_id: Uuid,
    title: String,
    title_exact_key: String,
    deleted: bool,
    authors: BTreeSet<String>,
    translators: BTreeSet<String>,
    categories: BTreeSet<String>,
    edition: Edition,
    evidence: Evidence,
}

/// The book a source key is linked to; a deleted book still counts.
#[derive(Debug, Serialize)]
pub(crate) struct SourceMatch {
    book_id: Uuid,
    slug: String,
    deleted: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Matches {
    normalizer_version: u32,
    /// The book already linked to the probe's source key, whatever its title (rule 1).
    source: Option<SourceMatch>,
    exact: Vec<Candidate>,
    near: Vec<Candidate>,
    /// More than `MAX_CANDIDATES` books matched; the near matches are cut first.
    truncated: bool,
}

/// The facts of one candidate before the evidence is drawn.
#[derive(Debug, Clone, Default)]
struct Facts {
    title_key: String,
    authors: BTreeSet<String>,
    translators: BTreeSet<String>,
    categories: BTreeSet<String>,
    edition: Edition,
}

fn title_kind(exact: bool) -> &'static str {
    if exact { "exact" } else { "loose" }
}

fn evidence(probe: &Probe, facts: &Facts) -> Evidence {
    Evidence {
        title: title_kind(facts.title_key == probe.title),
        shared_authors: probe
            .authors
            .intersection(&facts.authors)
            .cloned()
            .collect(),
        category_shared: probe
            .category
            .as_ref()
            .is_some_and(|category| facts.categories.contains(category)),
        same_edition: probe.edition == facts.edition,
        same_translators: probe.translators == facts.translators,
    }
}

/// The candidates for a probe, exact title matches first, each list by book id.
///
/// # Errors
/// A database failure.
pub(crate) async fn candidates(pool: &PgPool, probe: &Probe) -> Result<Matches, sqlx::Error> {
    let rows = title_rows(pool, probe).await?;
    let truncated = rows.len() > MAX_CANDIDATES;
    let versions: Vec<Uuid> = rows
        .iter()
        .take(MAX_CANDIDATES)
        .map(|row| row.try_get("version_id"))
        .collect::<Result<_, _>>()?;
    let mut facts = credit_facts(pool, &versions).await?;
    add_categories(pool, &versions, &mut facts).await?;
    let found: Vec<Candidate> = rows
        .iter()
        .take(MAX_CANDIDATES)
        .map(|row| candidate(row, probe, &mut facts))
        .collect::<Result<_, _>>()?;
    let (exact, near) = found
        .into_iter()
        .partition(|candidate| candidate.evidence.title == "exact");
    Ok(Matches {
        normalizer_version: NORMALIZER_VERSION,
        source: source_match(pool, probe).await?,
        exact,
        near,
        truncated,
    })
}

async fn source_match(pool: &PgPool, probe: &Probe) -> Result<Option<SourceMatch>, sqlx::Error> {
    let Some(key) = &probe.source else {
        return Ok(None);
    };
    let row = sqlx::query(
        "select b.id, b.slug, b.deleted_at is not null as deleted
           from book_sources s join books b on b.id = s.book_id where s.source_key = $1",
    )
    .bind(key.as_str())
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(SourceMatch {
            book_id: row.try_get("id")?,
            slug: row.try_get("slug")?,
            deleted: row.try_get("deleted")?,
        })
    })
    .transpose()
}

/// One more row than a reply holds, so a cut can be reported.
async fn title_rows(pool: &PgPool, probe: &Probe) -> Result<Vec<PgRow>, sqlx::Error> {
    sqlx::query(
        "select b.id as book_id, b.slug, b.deleted_at is not null as deleted, v.id as version_id,
             v.title, v.title_exact_key, v.edition_label, p.exact_key as publisher
         from books b
         join book_versions v on v.id = coalesce(b.current_version_id, b.latest_version_id)
         left join agents p on p.id = v.publisher_agent_id
         where v.title_exact_key = $1 or v.title_loose_key = $2
         order by (v.title_exact_key = $1) desc, b.id
         limit $3",
    )
    .bind(&probe.title)
    .bind(&probe.loose)
    .bind(i64::try_from(MAX_CANDIDATES + 1).unwrap_or(i64::MAX))
    .fetch_all(pool)
    .await
}

fn candidate(
    row: &PgRow,
    probe: &Probe,
    facts: &mut BTreeMap<Uuid, Facts>,
) -> Result<Candidate, sqlx::Error> {
    let version_id: Uuid = row.try_get("version_id")?;
    let mut found = facts.remove(&version_id).unwrap_or_default();
    found.title_key = row.try_get("title_exact_key")?;
    found.edition = Edition {
        publisher: row.try_get("publisher")?,
        label: label_key(
            row.try_get::<Option<String>, _>("edition_label")?
                .as_deref(),
        ),
    };
    Ok(Candidate {
        book_id: row.try_get("book_id")?,
        slug: row.try_get("slug")?,
        version_id,
        title: row.try_get("title")?,
        deleted: row.try_get("deleted")?,
        evidence: evidence(probe, &found),
        title_exact_key: found.title_key,
        authors: found.authors,
        translators: found.translators,
        categories: found.categories,
        edition: found.edition,
    })
}

fn label_key(label: Option<&str>) -> Option<String> {
    label.map(raw_key).filter(|key| !key.is_empty())
}

/// Writer and translator keys per version; a credit without an agent uses its raw name's key.
async fn credit_facts(
    pool: &PgPool,
    versions: &[Uuid],
) -> Result<BTreeMap<Uuid, Facts>, sqlx::Error> {
    let rows = sqlx::query(
        "select c.version_id, c.role, a.exact_key, c.raw_name
         from credits c left join agents a on a.id = c.agent_id
         where c.version_id = any($1) and c.role in ('writer', 'translator')",
    )
    .bind(versions)
    .fetch_all(pool)
    .await?;
    let mut facts: BTreeMap<Uuid, Facts> = BTreeMap::new();
    for row in rows {
        add_credit(&row, &mut facts)?;
    }
    Ok(facts)
}

/// One writer or translator credit; a credit without an agent uses its raw name's key.
fn add_credit(row: &PgRow, facts: &mut BTreeMap<Uuid, Facts>) -> Result<(), sqlx::Error> {
    let agent_key: Option<String> = row.try_get("exact_key")?;
    let raw: Option<String> = row.try_get("raw_name")?;
    let Some(name) = agent_key.or_else(|| raw.as_deref().map(raw_key)) else {
        return Ok(());
    };
    let entry = facts.entry(row.try_get("version_id")?).or_default();
    let role: String = row.try_get("role")?;
    let list = if role == "writer" {
        &mut entry.authors
    } else {
        &mut entry.translators
    };
    list.insert(name);
    Ok(())
}

fn raw_key(text: &str) -> String {
    ExactKey::new(text).as_str().to_owned()
}

async fn add_categories(
    pool: &PgPool,
    versions: &[Uuid],
    facts: &mut BTreeMap<Uuid, Facts>,
) -> Result<(), sqlx::Error> {
    let rows = sqlx::query(
        "select vc.version_id, c.exact_key
         from version_categories vc join categories c on c.id = vc.category_id
         where vc.version_id = any($1)",
    )
    .bind(versions)
    .fetch_all(pool)
    .await?;
    for row in rows {
        add_category(&row, facts)?;
    }
    Ok(())
}

fn add_category(row: &PgRow, facts: &mut BTreeMap<Uuid, Facts>) -> Result<(), sqlx::Error> {
    let entry = facts.entry(row.try_get("version_id")?).or_default();
    entry.categories.insert(row.try_get("exact_key")?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use domain_text::ExactKey;
    use serde_json::{Value, json};

    use super::{Edition, Facts, MatchBody, Probe, evidence};

    /// why: a literal can hold a composed nukta letter that the normalizer decomposes.
    fn k(text: &str) -> String {
        ExactKey::new(text).as_str().to_owned()
    }

    fn probe(body: Value) -> Result<Probe, &'static str> {
        let parsed: MatchBody = serde_json::from_value(body).map_err(|_| "body")?;
        Probe::parse(parsed)
    }

    fn base() -> Value {
        json!({
            "exact_key": k("পথের পাঁচালী"), "authors": [k("বিভূতিভূষণ বন্দ্যোপাধ্যায়")],
            "translators": [], "category": k("উপন্যাস"), "edition": {"publisher": null, "label": null}
        })
    }

    fn with(field: &str, value: Value) -> Value {
        let mut body = base();
        body.as_object_mut()
            .map(|map| map.insert(field.to_owned(), value));
        body
    }

    fn same_book() -> Facts {
        Facts {
            title_key: k("পথের পাঁচালী"),
            authors: [k("বিভূতিভূষণ বন্দ্যোপাধ্যায়")].into(),
            translators: std::collections::BTreeSet::new(),
            categories: [k("উপন্যাস"), k("ক্লাসিক")].into(),
            edition: Edition::default(),
        }
    }

    #[test]
    fn keys_the_normalizer_would_change_are_refused_by_field() {
        let cases = [
            (with("exact_key", json!("Pather Panchali")), "exact_key"),
            (with("exact_key", json!("")), "exact_key"),
            (with("exact_key", json!("পথের  পাঁচালী")), "exact_key"),
            (with("authors", json!(["বিভূতিভূষণ।"])), "authors"),
            (with("translators", json!(["১২"])), "translators"),
            (
                with("category", json!(format!(" {}", k("উপন্যাস")))),
                "category",
            ),
            (with("edition", json!({"label": "Second"})), "edition"),
            (with("authors", json!(vec!["a"; 101])), "authors"),
            (with("extra", json!(1)), "body"),
        ];
        let wrong: Vec<&str> = cases
            .iter()
            .filter(|(body, field)| probe(body.clone()).err() != Some(*field))
            .map(|(_, field)| *field)
            .collect();
        assert!(wrong.is_empty(), "not refused as expected: {wrong:?}");
    }

    #[test]
    fn a_normalized_probe_parses_with_optional_fields_absent() {
        assert!(probe(base()).is_ok());
        assert!(probe(json!({"exact_key": "pather panchali 2"})).is_ok());
    }

    #[test]
    fn evidence_states_what_agrees_without_classifying() -> Result<(), &'static str> {
        let probe = probe(base())?;
        let same = evidence(&probe, &same_book());
        assert_eq!(same.title, "exact");
        assert_eq!(same.shared_authors, vec![k("বিভূতিভূষণ বন্দ্যোপাধ্যায়")]);
        assert!(same.category_shared && same.same_edition && same.same_translators);

        let translated = Facts {
            translators: ["someone".to_owned()].into(),
            edition: Edition {
                publisher: None,
                label: Some("2".to_owned()),
            },
            title_key: k("পথের পাচালি"),
            ..same_book()
        };
        let differs = evidence(&probe, &translated);
        assert_eq!(differs.title, "loose");
        assert!(!differs.same_translators && !differs.same_edition);
        Ok(())
    }

    #[test]
    fn a_probe_without_category_never_shares_one() -> Result<(), &'static str> {
        let probe = probe(with("category", Value::Null))?;
        assert!(!evidence(&probe, &same_book()).category_shared);
        Ok(())
    }
}
