//! Catalog service: what books exist, who made them and how to find them.
//! This stage: schema, the public read routes, the publish intake (staged upload, D-121) and the
//! orphan sweep and verify jobs.

mod blobs;
pub mod cover;
pub mod epub;
pub mod http;
mod intake;
mod internal;
pub mod jobs;
pub mod preview;
mod publish;
mod reply;
mod slug;
mod store;

pub use blobs::{BlobId, BlobStore, Integrity};
pub use internal::peer_verifier;
use sqlx::migrate::Migrator;

/// The `catalog` database schema, embedded; applied only by the `migrate` one-shot.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
