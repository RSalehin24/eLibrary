//! Reader service: reading copies built from published EPUBs, and what a reader keeps of a book.
//! This stage: the copy tables and the catalog event pull that queues builds and withdraws copies.

use sqlx::migrate::Migrator;

pub mod build;
pub mod config;
mod copies;
pub mod epub;
pub mod epub_error;
pub mod epub_opf;
mod epub_path;
pub mod epub_toc;
pub(crate) mod epub_xml;
pub mod epub_zip;
pub mod events;
pub mod hash;
pub mod links;
mod make;
mod markup;
pub mod package;
pub mod package_store;
mod ready;
pub mod resources;
pub mod retry;
pub mod runner;
pub mod section_id;
pub mod sections;
pub mod text_layer;
mod xhtml;

/// The `reader` database schema, embedded; applied only by the `migrate` one-shot.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
