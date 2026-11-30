//! Ingestion service pieces shared by its two binaries: the API (`svc-ingestion`) and the
//! job worker (`svc-ingestion-worker`). Both use the one `ingestion` database.

use sqlx::migrate::Migrator;

/// The `ingestion` database schema, embedded; applied only by the `migrate` one-shot.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

pub mod api_config;
pub mod attempts;
pub mod build_package;
mod console;
pub mod curate;
pub mod curate_config;
pub mod curated;
pub mod curated_read;
pub mod curated_store;
pub mod epubcheck;
pub mod epubcheck_config;
pub mod identity_link;
mod job_actions;
mod job_reads;
pub mod manifest;
mod query;
pub mod queue;
pub(crate) mod reply;
mod request_action_route;
mod request_actions;
mod request_bulk;
mod request_create;
mod request_post;
mod request_reads;
pub mod requests;
pub mod retry;
mod review_reads;
pub mod ruleset;
pub mod ruleset_files;
pub mod runner;
pub mod scrape;
pub mod scrape_adapter;
pub mod scrape_cache;
pub mod scrape_client;
pub mod signed_in;
pub mod source_url;
pub mod steps;
pub mod transition;
pub mod worker;
