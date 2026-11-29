//! Where the curate executor finds its data: `ELIBRARY_INGESTION_DATA_ROOT` (the directory with
//! `scrape/` and `docs/`) and `ELIBRARY_RULESET_DIR` (a ruleset directory). Both or neither:
//! with neither set the worker registers no curate executor and a curate job fails with
//! `no_executor`, as before; one alone is a configuration error.

use std::path::PathBuf;

use platform_config::{ConfigError, ConfigSource};

const ROOT_KEY: &str = "ELIBRARY_INGESTION_DATA_ROOT";
const RULESET_KEY: &str = "ELIBRARY_RULESET_DIR";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurateConfig {
    pub data_root: PathBuf,
    pub ruleset_dir: PathBuf,
}

fn value(source: &impl ConfigSource, key: &str) -> Option<String> {
    source.get(key).filter(|text| !text.is_empty())
}

impl CurateConfig {
    /// `None` when neither setting is present.
    ///
    /// # Errors
    /// Only one of the two settings is present.
    pub fn load(source: &impl ConfigSource) -> Result<Option<Self>, ConfigError> {
        match (value(source, ROOT_KEY), value(source, RULESET_KEY)) {
            (None, None) => Ok(None),
            (Some(root), Some(ruleset)) => Ok(Some(Self {
                data_root: root.into(),
                ruleset_dir: ruleset.into(),
            })),
            (None, Some(_)) => Err(ConfigError::Missing {
                key: ROOT_KEY.to_owned(),
            }),
            (Some(_), None) => Err(ConfigError::Missing {
                key: RULESET_KEY.to_owned(),
            }),
        }
    }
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

    #[test]
    fn neither_setting_means_no_curation() {
        assert_eq!(CurateConfig::load(&source(&[])), Ok(None));
    }

    #[test]
    fn both_settings_are_read() {
        let both = source(&[(ROOT_KEY, "/data"), (RULESET_KEY, "/rules")]);
        let loaded = CurateConfig::load(&both);
        assert_eq!(
            loaded,
            Ok(Some(CurateConfig {
                data_root: "/data".into(),
                ruleset_dir: "/rules".into()
            }))
        );
    }

    #[test]
    fn one_setting_alone_is_an_error() {
        let alone = source(&[(ROOT_KEY, "/data")]);
        assert!(CurateConfig::load(&alone).is_err());
    }
}
