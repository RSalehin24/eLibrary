//! Catalog service: what books exist, who made them and how to find them.
//! This stage: schema, the public read routes, the publish intake (staged upload, D-121), the
//! internal reads (book facts, resync listing, EPUB stream, event pull), duplicate matching, the
//! Kindle send and status report, the Files tab and EPUB download and the orphan sweep and verify
//! jobs.

pub mod account_events;
mod agent_merge;
mod agents;
mod blobs;
mod browse;
pub mod cover;
mod downloads;
pub mod epub;
mod facets;
mod facts;
mod files;
pub mod http;
mod identity_link;
mod intake;
mod internal;
mod internal_reads;
mod internal_writes;
pub mod jobs;
mod kindle;
mod kindle_requests;
mod manage;
mod matching;
mod metadata;
mod outbox;
mod percent;
pub mod preview;
mod preview_route;
mod publish;
mod range;
mod reply;
mod restore;
pub mod search_index;
mod search_query;
mod shelf;
mod signed_in;
mod slug;
mod store;
mod taxonomy;

pub use blobs::{BlobId, BlobStore, Integrity};
pub use identity_link::IdentityLink;
pub use internal::peer_verifier;
pub use outbox::ORDER_LOCK as EVENT_ORDER_LOCK;
use sqlx::migrate::Migrator;

/// The `catalog` database schema, embedded; applied only by the `migrate` one-shot.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
