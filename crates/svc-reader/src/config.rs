//! Reader's settings beyond the common ones: where catalog is and the key reader signs its
//! service tokens with (D-101).

use crate::package_store::PackageStore;
use platform_config::{ConfigError, ConfigSource, read_own_signing_key};
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

const CATALOG_KEY: &str = "ELIBRARY_UPSTREAM_CATALOG";

/// What the loops need: where catalog is, the signing key and the package directory.
pub struct ReaderConfig {
    pub catalog_base: String,
    pub issuer: TokenIssuer,
    pub packages: PackageStore,
}

impl ReaderConfig {
    /// # Errors
    /// A missing or malformed setting, or an unreadable or short key.
    pub fn load(source: &impl ConfigSource) -> Result<Self, BuildError> {
        let catalog_base = base_url(source, CATALOG_KEY)?;
        let (key_id, secret) =
            read_own_signing_key(source)?.ok_or_else(|| ConfigError::Missing {
                key: "ELIBRARY_SERVICE_TOKEN_KEY_FILE".to_owned(),
            })?;
        let issuer = TokenIssuer::new(
            ServiceName::parse("reader")?,
            KeyId(key_id),
            SigningKey::from_hex(secret.expose())?,
        );
        Ok(Self {
            catalog_base,
            issuer,
            packages: PackageStore::from_config(source)?,
        })
    }
}

/// A required `http://` base URL without a trailing slash.
fn base_url(source: &impl ConfigSource, key: &str) -> Result<String, ConfigError> {
    let value = source.get(key).ok_or_else(|| ConfigError::Missing {
        key: key.to_owned(),
    })?;
    if !value.starts_with("http://") {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
        });
    }
    Ok(value.trim_end_matches('/').to_owned())
}

#[cfg(test)]
mod tests {
    use platform_config::MapSource;

    use super::*;

    #[test]
    fn base_urls_are_plain_http_and_lose_a_trailing_slash() {
        let with = |value: &str| MapSource::default().with(CATALOG_KEY, value);
        assert_eq!(
            base_url(&with("http://catalog:8080/"), CATALOG_KEY)
                .ok()
                .as_deref(),
            Some("http://catalog:8080")
        );
        assert!(base_url(&with("https://catalog"), CATALOG_KEY).is_err());
        assert!(base_url(&MapSource::default(), CATALOG_KEY).is_err());
    }
}
