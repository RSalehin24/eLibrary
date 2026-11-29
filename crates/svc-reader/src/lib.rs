//! Reader service: reading copies built from published EPUBs, and what a reader keeps of a book.
//! This stage: the copy tables and the catalog event pull that queues builds and withdraws copies.

use sqlx::migrate::Migrator;

pub mod config;
mod copies;
pub mod events;
pub mod runner;

/// The `reader` database schema, embedded; applied only by the `migrate` one-shot.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
