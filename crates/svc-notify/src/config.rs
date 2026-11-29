//! Notify's settings beyond the common ones: where identity is, the key it signs service tokens
//! with and the keys of the services that may call it (D-101). Mail relay settings are read by
//! `smtp::SmtpSettings`.

use platform_config::{ConfigError, ConfigSource, read_own_signing_key, read_peer_keys};
use platform_service_token::{
    KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};

type BuildError = Box<dyn std::error::Error + Send + Sync>;

const IDENTITY_KEY: &str = "ELIBRARY_UPSTREAM_IDENTITY";
const CATALOG_KEY: &str = "ELIBRARY_UPSTREAM_CATALOG";
const APPROVED_KEY: &str = "ELIBRARY_KINDLE_SENDER_APPROVED";

/// What the sender and puller need to reach identity and catalog, and who may call notify.
pub struct NotifyConfig {
    pub identity_base: String,
    pub catalog_base: String,
    /// The owner confirmed that our sender is on the Kindle "approved senders" list; without it
    /// every Kindle delivery is refused with `sender_not_approved` (REQ-NTF-006).
    pub kindle_sender_approved: bool,
    pub issuer: TokenIssuer,
    pub verifier: Verifier,
}

impl NotifyConfig {
    /// # Errors
    /// A missing or malformed setting, or an unreadable or short key.
    pub fn load(source: &impl ConfigSource) -> Result<Self, BuildError> {
        let identity_base = base_url(source, IDENTITY_KEY)?;
        let catalog_base = base_url(source, CATALOG_KEY)?;
        let kindle_sender_approved = approved(source)?;
        let (key_id, secret) =
            read_own_signing_key(source)?.ok_or_else(|| ConfigError::Missing {
                key: "ELIBRARY_SERVICE_TOKEN_KEY_FILE".to_owned(),
            })?;
        let issuer = TokenIssuer::new(
            ServiceName::parse("notify")?,
            KeyId(key_id),
            SigningKey::from_hex(secret.expose())?,
        );
        Ok(Self {
            identity_base,
            catalog_base,
            kindle_sender_approved,
            issuer,
            verifier: Verifier::new(ServiceName::parse("notify")?, peer_ring(source)?),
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

/// `true` or `false`; unset means `false`, so a forgotten setting refuses instead of sending.
fn approved(source: &impl ConfigSource) -> Result<bool, ConfigError> {
    match source.get(APPROVED_KEY).as_deref().map(str::trim) {
        None | Some("" | "false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(ConfigError::InvalidValue {
            key: APPROVED_KEY.to_owned(),
        }),
    }
}

fn peer_ring(source: &impl ConfigSource) -> Result<KeyRing, BuildError> {
    let mut ring = KeyRing::default();
    for peer in read_peer_keys(source)? {
        let owner = KeyOwner {
            service: ServiceName::parse(&peer.service)?,
            id: KeyId(peer.key_id),
        };
        ring = ring.with(owner, SigningKey::from_hex(peer.secret.expose())?);
    }
    Ok(ring)
}

#[cfg(test)]
mod tests {
    use platform_config::MapSource;

    use super::*;

    fn source(value: &str) -> MapSource {
        MapSource::default().with(APPROVED_KEY, value)
    }

    #[test]
    fn approval_defaults_to_refusing() {
        assert_eq!(approved(&MapSource::default()).ok(), Some(false));
        assert_eq!(approved(&source("")).ok(), Some(false));
        assert_eq!(approved(&source("false")).ok(), Some(false));
        assert_eq!(approved(&source("true")).ok(), Some(true));
    }

    #[test]
    fn approval_refuses_anything_else() {
        assert!(approved(&source("yes")).is_err());
        assert!(approved(&source("1")).is_err());
    }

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
