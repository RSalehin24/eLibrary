//! The scrape cache on disk and in `scrape_pages` (domain model section 4): page bodies are
//! files named by their SHA-256 under `scrape/<request>/`, written to a temporary name and
//! renamed, and one row per page key records what was fetched. A retry finds its rows and
//! reuses the files. No body is ever stored in a row.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use platform_random::to_hex;
use platform_time::Instant;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use domain_compose::LeafState;

/// The cache directory of one request under the ingestion data root.
#[must_use]
pub fn dir(root: &Path, request: Uuid) -> PathBuf {
    root.join("scrape").join(request.to_string())
}

/// SHA-256 of `bytes` as lower-case hex.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

/// Writes `bytes` under their hash and returns it. A file with that name is already the same
/// content (the name is the hash), so it is left alone.
///
/// # Errors
/// On an I/O failure.
pub fn write_body(root: &Path, request: Uuid, bytes: &[u8]) -> std::io::Result<String> {
    let hash = sha256_hex(bytes);
    write_named(&dir(root, request), &hash, bytes)?;
    Ok(hash)
}

/// Writes `name` in `dir` through a temporary file and a rename, creating the directory.
///
/// # Errors
/// On an I/O failure.
pub fn write_named(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let path = dir.join(name);
    if path.exists() && name != "manifest.json" {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!("{name}.tmp"));
    fs::write(&temp, bytes)?;
    fs::rename(&temp, path)
}

/// Reads a cached body, at most `limit` bytes; `None` when the file is gone or longer.
#[must_use]
pub fn read_body(root: &Path, request: Uuid, (hash, limit): (&str, u64)) -> Option<Vec<u8>> {
    let file = fs::File::open(dir(root, request).join(hash)).ok()?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

/// What one row of `scrape_pages` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRow {
    pub url_key: String,
    /// `landing`, `toc`, `lesson`, `topic` or `image`.
    pub kind: &'static str,
    pub http_status: i32,
    pub sha256: String,
    pub size_bytes: i64,
    pub state: LeafState,
}

fn state_name(state: LeafState) -> &'static str {
    match state {
        LeafState::Text => "text",
        LeafState::EmptyAtSource => "empty_at_source",
        LeafState::Locked => "locked",
        LeafState::Unreachable => "unreachable",
    }
}

fn state_of(name: &str) -> Option<LeafState> {
    match name {
        "text" => Some(LeafState::Text),
        "empty_at_source" => Some(LeafState::EmptyAtSource),
        "locked" => Some(LeafState::Locked),
        "unreachable" => Some(LeafState::Unreachable),
        _ => None,
    }
}

/// Records a page. A page already recorded for this key stays as it was: a changed hash within
/// one run is not allowed to overwrite the first.
///
/// # Errors
/// On a database error.
pub async fn save_page(
    pool: &PgPool,
    (request, at): (Uuid, Instant),
    row: &PageRow,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into scrape_pages
            (request_id, url_key, kind, http_status, sha256, size_bytes, path, leaf_state, fetched_at)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         on conflict (request_id, url_key) do nothing",
    )
    .bind(request)
    .bind(&row.url_key)
    .bind(row.kind)
    .bind(row.http_status)
    .bind(&row.sha256)
    .bind(row.size_bytes)
    .bind(format!("scrape/{request}/{}", row.sha256))
    .bind(state_name(row.state))
    .bind(at.to_offset_date_time())
    .execute(pool)
    .await?;
    Ok(())
}

/// Every page recorded for the request, by url key.
///
/// # Errors
/// On a database error.
pub async fn load_pages(pool: &PgPool, request: Uuid) -> Result<Vec<PageRow>, sqlx::Error> {
    let rows: Vec<(String, String, i32, String, i64, String)> = sqlx::query_as(
        "select url_key, kind, http_status, sha256, size_bytes, leaf_state
           from scrape_pages where request_id = $1 order by url_key",
    )
    .bind(request)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(url_key, kind, http_status, sha256, size_bytes, state)| {
            Some(PageRow {
                url_key,
                kind: kind_name(&kind)?,
                http_status,
                sha256,
                size_bytes,
                state: state_of(&state)?,
            })
        })
        .collect())
}

fn kind_name(name: &str) -> Option<&'static str> {
    ["landing", "toc", "lesson", "topic", "image"]
        .into_iter()
        .find(|known| *known == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_names_the_file_and_a_second_write_changes_nothing() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("scrape-cache-{}", std::process::id()));
        let request = Uuid::from_u128(1);
        let hash = write_body(&root, request, b"page")?;
        assert_eq!(hash, sha256_hex(b"page"));
        assert_eq!(
            read_body(&root, request, (&hash, 100)),
            Some(b"page".to_vec())
        );
        assert_eq!(write_body(&root, request, b"page")?, hash);
        assert_eq!(
            read_body(&root, request, (&hash, 3)),
            None,
            "longer than the limit"
        );
        assert_eq!(read_body(&root, request, (&"0".repeat(64), 100)), None);
        fs::remove_dir_all(&root)
    }

    #[test]
    fn the_known_vector_for_sha256() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
