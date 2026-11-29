//! Facet filters of the public list (catalog search design, "Normalization and query" 5):
//! `writer`, `translator`, `editor`, `compiler`, `publisher`, `series`, `category` (ids) and `language`
//! (`bn` or `en`). Values of one facet are alternatives (OR, the parameter repeats); different
//! facets all must hold (AND). A filter is an overlap with the arrays of `search_docs`.

use sqlx::Postgres;
use sqlx::postgres::PgArguments;
use sqlx::query::Query;
use uuid::Uuid;

/// Most values of one facet in one request (my choice).
pub(crate) const MAX_VALUES: usize = 20;

/// The facets a request asked for; an empty list is no filter on that facet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Filters {
    pub(crate) writers: Vec<Uuid>,
    pub(crate) translators: Vec<Uuid>,
    pub(crate) editors: Vec<Uuid>,
    pub(crate) compilers: Vec<Uuid>,
    pub(crate) publishers: Vec<Uuid>,
    pub(crate) series: Vec<Uuid>,
    pub(crate) categories: Vec<Uuid>,
    pub(crate) languages: Vec<String>,
}

/// Why a facet value is refused: the facet's parameter name.
pub(crate) type Refused = &'static str;

fn push_id(list: &mut Vec<Uuid>, (name, value): (&'static str, &str)) -> Result<(), Refused> {
    let id = Uuid::parse_str(value).map_err(|_| name)?;
    if list.len() >= MAX_VALUES {
        return Err(name);
    }
    if !list.contains(&id) {
        list.push(id);
    }
    Ok(())
}

fn push_language(list: &mut Vec<String>, value: &str) -> Result<(), Refused> {
    if !matches!(value, "bn" | "en") || list.len() >= MAX_VALUES {
        return Err("language");
    }
    if !list.iter().any(|known| known == value) {
        list.push(value.to_owned());
    }
    Ok(())
}

/// Binds the eight id arrays and the languages, in the order the predicate numbers them.
pub(crate) fn bind<'q>(
    query: Query<'q, Postgres, PgArguments>,
    filters: &'q Filters,
) -> Query<'q, Postgres, PgArguments> {
    query
        .bind(&filters.writers)
        .bind(&filters.translators)
        .bind(&filters.editors)
        .bind(&filters.compilers)
        .bind(&filters.publishers)
        .bind(&filters.series)
        .bind(&filters.categories)
        .bind(&filters.languages)
}

/// [`bind`] for a query that only has the facet placeholders when a facet was asked for.
pub(crate) fn bind_if_any<'q>(
    query: Query<'q, Postgres, PgArguments>,
    filters: &'q Filters,
) -> Query<'q, Postgres, PgArguments> {
    if filters.is_empty() {
        query
    } else {
        bind(query, filters)
    }
}

impl Filters {
    /// Whether no facet was asked for.
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether `name` is a facet parameter.
    pub(crate) fn is_facet(name: &str) -> bool {
        matches!(
            name,
            "writer"
                | "translator"
                | "editor"
                | "compiler"
                | "publisher"
                | "series"
                | "category"
                | "language"
        )
    }

    /// Adds one `name=value`; `name` must be a facet.
    pub(crate) fn add(&mut self, name: &str, value: &str) -> Result<(), Refused> {
        match name {
            "writer" => push_id(&mut self.writers, ("writer", value)),
            "translator" => push_id(&mut self.translators, ("translator", value)),
            "editor" => push_id(&mut self.editors, ("editor", value)),
            "compiler" => push_id(&mut self.compilers, ("compiler", value)),
            "publisher" => push_id(&mut self.publishers, ("publisher", value)),
            "series" => push_id(&mut self.series, ("series", value)),
            "category" => push_id(&mut self.categories, ("category", value)),
            "language" => push_language(&mut self.languages, value),
            _ => Err("query"),
        }
    }
}

/// The predicate over a `search_docs` row `d`: each facet is either unset (`'{}'`) or overlaps.
/// The parameters are the eight id arrays and the languages in the order of [`Filters`], starting at `$first`.
#[must_use]
pub(crate) fn predicate(first: usize) -> String {
    let columns = [
        ("writers", "uuid"),
        ("translators", "uuid"),
        ("editors", "uuid"),
        ("compilers", "uuid"),
        ("publishers", "uuid"),
        ("series_ids", "uuid"),
        ("category_ids", "uuid"),
    ];
    let mut parts: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, (column, kind))| {
            let n = first + i;
            format!("(cardinality(${n}::{kind}[]) = 0 or d.{column} && ${n}::{kind}[])")
        })
        .collect();
    let n = first + columns.len();
    parts.push(format!(
        "(cardinality(${n}::text[]) = 0 or d.language = any(${n}::text[]))"
    ));
    parts.join(" and ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_of_one_facet_repeat_and_are_distinct() {
        let mut filters = Filters::default();
        let id = "00000000-0000-7000-8000-0000000000a1";
        assert_eq!(filters.add("writer", id), Ok(()));
        assert_eq!(filters.add("writer", id), Ok(()));
        assert_eq!(
            filters.add("writer", "00000000-0000-7000-8000-0000000000a2"),
            Ok(())
        );
        assert_eq!(filters.writers.len(), 2);
        assert_eq!(filters.add("language", "bn"), Ok(()));
        assert_eq!(filters.languages, ["bn"]);
    }

    #[test]
    fn bad_values_name_their_facet() {
        let mut filters = Filters::default();
        assert_eq!(filters.add("writer", "x"), Err("writer"));
        assert_eq!(filters.add("language", "fr"), Err("language"));
        assert_eq!(filters.add("category", ""), Err("category"));
    }

    #[test]
    fn a_facet_takes_at_most_the_bound() {
        let mut filters = Filters::default();
        let ids: Vec<String> = (0..=MAX_VALUES as u128)
            .map(|n| Uuid::from_u128(n).to_string())
            .collect();
        let results: Vec<Result<(), Refused>> =
            ids.iter().map(|id| filters.add("series", id)).collect();
        assert_eq!(results.iter().filter(|r| r.is_err()).count(), 1);
        assert_eq!(filters.series.len(), MAX_VALUES);
    }

    #[test]
    fn the_predicate_numbers_its_parameters_from_the_first() {
        let text = predicate(4);
        assert!(
            text.contains("$4::uuid[]")
                && text.contains("$10::uuid[]")
                && text.contains("$11::text[]")
        );
        assert!(Filters::is_facet("category") && !Filters::is_facet("q"));
    }
}
