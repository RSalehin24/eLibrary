//! The API binary's settings beyond the common ones: where identity is, the key ingestion signs
//! its service tokens with, and the peer keys that may call it (D-101). The worker does not
//! read these.

use platform_config::{ConfigError, ConfigSource, read_own_signing_key, read_peer_keys};
use platform_service_token::{
    KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

const IDENTITY_KEY: &str = "ELIBRARY_UPSTREAM_IDENTITY";

/// What the signed-in routes need besides the database.
pub struct ApiConfig {
    pub identity_base: String,
    pub verifier: Verifier,
    pub issuer: TokenIssuer,
}

impl ApiConfig {
    /// # Errors
    /// A missing or malformed setting, or an unreadable or short key.
    pub fn load(source: &impl ConfigSource) -> Result<Self, BuildError> {
        let identity_base = base_url(source, IDENTITY_KEY)?;
        let (key_id, secret) =
            read_own_signing_key(source)?.ok_or_else(|| ConfigError::Missing {
                key: "ELIBRARY_SERVICE_TOKEN_KEY_FILE".to_owned(),
            })?;
        let issuer = TokenIssuer::new(
            ServiceName::parse("ingestion")?,
            KeyId(key_id),
            SigningKey::from_hex(secret.expose())?,
        );
        Ok(Self {
            identity_base,
            verifier: peer_verifier(source)?,
            issuer,
        })
    }
}

fn peer_verifier(source: &impl ConfigSource) -> Result<Verifier, BuildError> {
    let mut ring = KeyRing::default();
    for peer in read_peer_keys(source)? {
        let owner = KeyOwner {
            service: ServiceName::parse(&peer.service)?,
            id: KeyId(peer.key_id),
        };
        ring = ring.with(owner, SigningKey::from_hex(peer.secret.expose())?);
    }
    Ok(Verifier::new(ServiceName::parse("ingestion")?, ring))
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
    fn the_identity_url_is_plain_http_without_a_trailing_slash() {
        let with = |value: &str| MapSource::default().with(IDENTITY_KEY, value);
        assert_eq!(
            base_url(&with("http://identity:8080/"), IDENTITY_KEY)
                .ok()
                .as_deref(),
            Some("http://identity:8080")
        );
        assert!(base_url(&with("https://identity"), IDENTITY_KEY).is_err());
        assert!(base_url(&MapSource::default(), IDENTITY_KEY).is_err());
    }
}
