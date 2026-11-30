//! Where the worker finds epubcheck: `ELIBRARY_EPUBCHECK_JAR` is the switch (absent means no
//! epubcheck is configured, and the `build` executor then refuses to publish, since the check is
//! mandatory); `ELIBRARY_JAVA` (default `java`), `ELIBRARY_EPUBCHECK_HEAP_MB` (default 256, 64 to
//! 2048) and `ELIBRARY_EPUBCHECK_TIMEOUT_SECS` (default 120, 5 to 1800) tune the run. Another
//! setting without the jar is a configuration error, not a silent no-op.

use std::path::PathBuf;
use std::time::Duration;

use platform_config::{ConfigError, ConfigSource};

use crate::epubcheck::Checker;

const JAR_KEY: &str = "ELIBRARY_EPUBCHECK_JAR";
const JAVA_KEY: &str = "ELIBRARY_JAVA";
const HEAP_KEY: &str = "ELIBRARY_EPUBCHECK_HEAP_MB";
const TIMEOUT_KEY: &str = "ELIBRARY_EPUBCHECK_TIMEOUT_SECS";

fn value(source: &impl ConfigSource, key: &str) -> Option<String> {
    source.get(key).filter(|text| !text.is_empty())
}

/// A whole number in `range` (digits only, no sign or space), or `default` when absent.
fn number(
    source: &impl ConfigSource,
    (key, default): (&str, u64),
    range: std::ops::RangeInclusive<u64>,
) -> Result<u64, ConfigError> {
    let invalid = || ConfigError::InvalidValue {
        key: key.to_owned(),
    };
    let Some(text) = value(source, key) else {
        return Ok(default);
    };
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    let parsed = text.parse::<u64>().ok().filter(|_| digits);
    parsed.filter(|n| range.contains(n)).ok_or_else(invalid)
}

/// The configured runner, or `None` when nothing about epubcheck is set.
///
/// # Errors
/// A setting is present without the jar, or a number is out of its bounds.
pub fn load(source: &impl ConfigSource) -> Result<Option<Checker>, ConfigError> {
    let others = [JAVA_KEY, HEAP_KEY, TIMEOUT_KEY];
    let Some(jar) = value(source, JAR_KEY) else {
        let stray = others.iter().any(|key| value(source, key).is_some());
        return stray
            .then(|| ConfigError::Missing {
                key: JAR_KEY.to_owned(),
            })
            .map_or(Ok(None), Err);
    };
    let heap = number(source, (HEAP_KEY, 256), 64..=2048)?;
    let seconds = number(source, (TIMEOUT_KEY, 120), 5..=1800)?;
    Ok(Some(Checker {
        java: value(source, JAVA_KEY).map_or_else(|| PathBuf::from("java"), PathBuf::from),
        jar: PathBuf::from(jar),
        heap_mb: u32::try_from(heap).map_err(|_| ConfigError::InvalidValue {
            key: HEAP_KEY.to_owned(),
        })?,
        timeout: Duration::from_secs(seconds),
    }))
}

#[cfg(test)]
mod tests {
    use platform_config::MapSource;

    use super::*;

    fn source(pairs: &[(&str, &str)]) -> MapSource {
        pairs
            .iter()
            .fold(MapSource::default(), |map, (k, v)| map.with(k, v))
    }

    fn invalid(key: &str) -> Result<Option<Checker>, ConfigError> {
        Err(ConfigError::InvalidValue {
            key: key.to_owned(),
        })
    }

    fn loaded(pairs: &[(&str, &str)]) -> Result<Option<Checker>, ConfigError> {
        load(&source(pairs))
    }

    fn checker((java, jar): (&str, &str), (heap_mb, seconds): (u32, u64)) -> Checker {
        Checker {
            java: java.into(),
            jar: jar.into(),
            heap_mb,
            timeout: Duration::from_secs(seconds),
        }
    }

    #[test]
    fn nothing_set_means_no_epubcheck() {
        assert_eq!(loaded(&[]), Ok(None));
    }

    #[test]
    fn the_jar_alone_gives_the_defaults() {
        assert_eq!(
            loaded(&[(JAR_KEY, "/t/epubcheck.jar")]),
            Ok(Some(checker(("java", "/t/epubcheck.jar"), (256, 120))))
        );
    }

    #[test]
    fn all_four_settings_are_read() {
        let all = [
            (JAR_KEY, "/t/e.jar"),
            (JAVA_KEY, "/usr/bin/java"),
            (HEAP_KEY, "512"),
            (TIMEOUT_KEY, "300"),
        ];
        assert_eq!(
            loaded(&all),
            Ok(Some(checker(("/usr/bin/java", "/t/e.jar"), (512, 300))))
        );
    }

    #[test]
    fn another_setting_without_the_jar_is_missing_the_jar() {
        let missing = ConfigError::Missing {
            key: JAR_KEY.to_owned(),
        };
        assert_eq!(loaded(&[(HEAP_KEY, "256")]), Err(missing));
    }

    #[test]
    fn the_bounds_hold_at_their_edges() {
        let with = |key, text| loaded(&[(JAR_KEY, "/j"), (key, text)]);
        assert_eq!(
            with(HEAP_KEY, "64"),
            Ok(Some(checker(("java", "/j"), (64, 120))))
        );
        assert_eq!(
            with(HEAP_KEY, "2048"),
            Ok(Some(checker(("java", "/j"), (2048, 120))))
        );
        assert_eq!(with(HEAP_KEY, "63"), invalid(HEAP_KEY));
        assert_eq!(with(HEAP_KEY, "2049"), invalid(HEAP_KEY));
        assert_eq!(
            with(TIMEOUT_KEY, "5"),
            Ok(Some(checker(("java", "/j"), (256, 5))))
        );
        assert_eq!(
            with(TIMEOUT_KEY, "1800"),
            Ok(Some(checker(("java", "/j"), (256, 1800))))
        );
        assert_eq!(with(TIMEOUT_KEY, "4"), invalid(TIMEOUT_KEY));
        assert_eq!(with(TIMEOUT_KEY, "1801"), invalid(TIMEOUT_KEY));
    }

    #[test]
    fn a_number_with_a_sign_a_space_or_letters_is_invalid_and_empty_is_the_default() {
        let with = |text: &str| loaded(&[(JAR_KEY, "/j"), (HEAP_KEY, text)]);
        let rejected = |bad: &&str| with(bad) == invalid(HEAP_KEY);
        assert!([" 256", "+256", "abc", "2 56"].iter().all(rejected));
        assert_eq!(with(""), Ok(Some(checker(("java", "/j"), (256, 120)))));
    }
}
