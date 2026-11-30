//! Reader service: reading copies built from published EPUBs, and what a reader keeps of a book.
//! This stage: the catalog event pull, the copy build, and the first signed-in route.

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
pub mod highlights;
pub mod identity_events;
pub mod identity_link;
mod internal;
pub mod links;
mod make;
mod markup;
mod opens;
pub mod package;
pub mod package_store;
pub mod personal;
mod personal_routes;
pub mod preferences;
mod reading;
mod ready;
mod reply;
pub mod resources;
pub mod resync;
pub mod retry;
pub mod runner;
pub mod search;
pub mod section_id;
pub mod sections;
pub mod signed_in;
pub mod text_layer;
mod ticketed;
mod xhtml;

/// The `reader` database schema, embedded; applied only by the `migrate` one-shot.
pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");
