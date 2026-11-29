//! Reader's settings beyond the common ones: where catalog is and the key reader signs its
//! service tokens with (D-101).

use crate::package_store::PackageStore;
use platform_config::{ConfigError, ConfigSource, read_own_signing_key, read_peer_keys};
use platform_service_token::{
    KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

const CATALOG_KEY: &str = "ELIBRARY_UPSTREAM_CATALOG";
const IDENTITY_KEY: &str = "ELIBRARY_UPSTREAM_IDENTITY";

/// What the loops need: where catalog is, the signing key and the package directory.
pub struct ReaderConfig {
    pub catalog_base: String,
    pub identity_base: String,
    pub verifier: Verifier,
    pub issuer: TokenIssuer,
    pub packages: PackageStore,
}

impl ReaderConfig {
    /// # Errors
    /// A missing or malformed setting, or an unreadable or short key.
    pub fn load(source: &impl ConfigSource) -> Result<Self, BuildError> {
        let catalog_base = base_url(source, CATALOG_KEY)?;
        let identity_base = base_url(source, IDENTITY_KEY)?;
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
            identity_base,
            verifier: peer_verifier(source)?,
            issuer,
            packages: PackageStore::from_config(source)?,
        })
    }
}

/// The verifier of tokens addressed to the reader, with the peer keys of `ELIBRARY_SERVICE_CALLERS`
/// (D-101).
fn peer_verifier(source: &impl ConfigSource) -> Result<Verifier, BuildError> {
    let mut ring = KeyRing::default();
    for peer in read_peer_keys(source)? {
        let owner = KeyOwner {
            service: ServiceName::parse(&peer.service)?,
            id: KeyId(peer.key_id),
        };
        ring = ring.with(owner, SigningKey::from_hex(peer.secret.expose())?);
    }
    Ok(Verifier::new(ServiceName::parse("reader")?, ring))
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
