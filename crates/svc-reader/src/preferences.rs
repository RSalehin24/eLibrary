//! Reader preferences (D-48): theme, font, size, line height and margins, one set per user. The
//! allowed values are provisional (assistant proposal) until the UX design fixes them.

use platform_time::Instant;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

const THEMES: [&str; 4] = ["system", "light", "dark", "sepia"];
const MARGINS: [&str; 3] = ["narrow", "normal", "wide"];
const SIZES: std::ops::RangeInclusive<i32> = 12..=40;
const LINE_HEIGHTS: std::ops::RangeInclusive<f64> = 1.0..=3.0;
const LONGEST_FONT: usize = 60;

/// What a user who never saved preferences gets.
fn defaults() -> Preferences {
    Preferences {
        theme: "system".to_owned(),
        font_family: "system".to_owned(),
        size: 18,
        line_height: 1.6,
        margins: "normal".to_owned(),
        revision: 0,
    }
}

/// A full set of preferences; `revision` is 0 until the first save.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Preferences {
    pub theme: String,
    pub font_family: String,
    pub size: i32,
    pub line_height: f64,
    pub margins: String,
    pub revision: i64,
}

/// The set a client sends; it replaces the stored one.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPreferences {
    pub theme: String,
    pub font_family: String,
    pub size: i32,
    pub line_height: f64,
    pub margins: String,
}

impl NewPreferences {
    /// The name of the first field outside its allowed values.
    #[must_use]
    pub fn invalid_field(&self) -> Option<&'static str> {
        let font = self.font_family.chars().count();
        let checks = [
            ("theme", THEMES.contains(&self.theme.as_str())),
            (
                "font_family",
                (1..=LONGEST_FONT).contains(&font)
                    && !self.font_family.chars().any(char::is_control),
            ),
            ("size", SIZES.contains(&self.size)),
            ("line_height", LINE_HEIGHTS.contains(&self.line_height)),
            ("margins", MARGINS.contains(&self.margins.as_str())),
        ];
        checks.iter().find(|(_, fine)| !fine).map(|(name, _)| *name)
    }
}

/// The user's preferences, or the defaults.
///
/// # Errors
/// The database refused.
pub async fn load(connection: &mut PgConnection, user: Uuid) -> Result<Preferences, sqlx::Error> {
    let stored = sqlx::query_as(
        "select theme, font_family, size, line_height::float8 as line_height, margins, revision
         from preferences where user_id = $1",
    )
    .bind(user)
    .fetch_optional(connection)
    .await?;
    Ok(stored.unwrap_or_else(defaults))
}

/// Replaces the user's preferences and returns them with the next revision.
///
/// # Errors
/// The database refused.
pub async fn save(
    connection: &mut PgConnection,
    user: Uuid,
    (new, now): (&NewPreferences, Instant),
) -> Result<Preferences, sqlx::Error> {
    sqlx::query_as(
        "insert into preferences (user_id, theme, font_family, size, line_height, margins, revision, updated_at)
         values ($1, $2, $3, $4, $5::float8::numeric(3,2), $6, 1, $7)
         on conflict (user_id) do update
             set theme = excluded.theme, font_family = excluded.font_family, size = excluded.size,
                 line_height = excluded.line_height, margins = excluded.margins,
                 revision = preferences.revision + 1, updated_at = excluded.updated_at
         returning theme, font_family, size, line_height::float8 as line_height, margins, revision",
    )
    .bind(user)
    .bind(&new.theme)
    .bind(&new.font_family)
    .bind(new.size)
    .bind(new.line_height)
    .bind(&new.margins)
    .bind(now.to_offset_date_time())
    .fetch_one(connection)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> NewPreferences {
        NewPreferences {
            theme: "sepia".to_owned(),
            font_family: "serif".to_owned(),
            size: 20,
            line_height: 1.5,
            margins: "wide".to_owned(),
        }
    }

    #[test]
    fn a_valid_set_has_no_invalid_field() {
        assert_eq!(valid().invalid_field(), None);
    }

    fn flaw(change: fn(&mut NewPreferences)) -> Option<&'static str> {
        let mut set = valid();
        change(&mut set);
        set.invalid_field()
    }

    #[test]
    fn the_first_bad_field_is_named() {
        assert_eq!(flaw(|s| s.theme = "neon".to_owned()), Some("theme"));
        assert_eq!(flaw(|s| s.font_family = String::new()), Some("font_family"));
        assert_eq!(flaw(|s| s.size = 11), Some("size"));
        assert_eq!(flaw(|s| s.line_height = f64::NAN), Some("line_height"));
        assert_eq!(flaw(|s| s.margins = "huge".to_owned()), Some("margins"));
    }
}
