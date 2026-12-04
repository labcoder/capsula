//! Brain-local account records; no credentials are part of the shell protocol.

pub mod account;
pub mod anthropic;
pub(crate) mod authority;
pub mod catalog;
pub mod clock;
#[cfg(debug_assertions)]
pub mod draw_check;
pub mod error;
pub(crate) mod facts;
pub mod github;
pub mod http_client;
#[cfg(debug_assertions)]
pub mod image_check;
pub(crate) mod issuing;
pub mod local;
pub mod marker;
#[cfg(debug_assertions)]
pub mod marks_check;
pub mod model;
pub mod oauth;
#[cfg(debug_assertions)]
pub mod provenance;
pub mod records;
pub mod vault;
