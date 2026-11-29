//! Catalog service: what books exist, who made them and how to find them.
//! This stage: schema, the public read routes, the publish intake (staged upload, D-121), the
//! internal reads (book facts, resync listing, EPUB stream, event pull), duplicate matching, the
//! Kindle status report and the orphan sweep and verify jobs.

mod blobs;
pub mod cover;
pub mod epub;
mod facts;
pub mod http;
mod intake;
mod internal;
mod internal_reads;
mod internal_writes;
pub mod jobs;
mod kindle;
mod matching;
mod outbox;
pub mod preview;
mod publish;
mod range;
mod reply;
mod slug;
mod store;

pub use blobs::{BlobId, BlobStore, Integrity};
pub use internal::peer_verifier;
pub use outbox::ORDER_LOCK as EVENT_ORDER_LOCK;
use sqlx::migrate::Migrator;

/// The `catalog` database schema, embedded; applied only by the `migrate` one-shot.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
