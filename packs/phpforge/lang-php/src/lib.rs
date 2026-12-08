//! PHPForge language pack: PHP support built on tree-sitter.
//!
//! - [`parser`] indexes a file into a [`model::FileIndex`] (namespaces, imports, classes,
//!   members, functions, docblocks and attributes).
//! - [`docblock`] parses PHPDoc including Doctrine/Symfony annotations.
//! - [`index::ProjectIndex`] indexes a workspace in parallel with an mtime-keyed cache,
//!   fuzzy symbol search, file structure and lazy vendor resolution.
//! - [`hover`] renders index-based hover markdown.
//! - [`complete`] and [`context`]: completion of expected values (metadata, attributes) and
//!   from the caret's context (variables, keywords, members to override).
//! - [`generate`] implements the "Generate" actions (constructor, accessors, overrides, ...).
//! - [`navigate`] Go to Declaration, Find Usages, implementations and gutter markers.
//! - [`hierarchy`] Type, Method and Call Hierarchy.
//! - [`rename`] Rename on the index: dialog labels and name clashes.
//! - [`refactor`] Extract / Introduce (variable, constant, field, parameter, method) and
//!   Inline.
//! - [`create`] Create symbols from usage (methods, fields, constants, functions, classes).
//! - [`stubs`] PHP's own symbols from phpstorm-stubs (the "PHP Runtime").
//! - [`lsp`] describes how to launch the built-in php-lsp.
//! - [`style`] brace placement and blank lines of the PHP code style.
//! - [`imports`], [`rearrange`] and [`cleanup`]: Optimize Imports, Rearrange Code and Code
//!   Cleanup (also run as Actions on Save).

pub mod attributes;
pub mod callsite;
pub mod cleanup;
pub mod complete;
pub mod composer;
pub mod context;
pub mod create;
pub mod dataflow;
pub mod docblock;
pub mod fuzzy;
pub mod generate;
pub mod hierarchy;
pub mod highlight;
pub mod hover;
pub mod imports;
pub mod index;
pub mod injections;
pub mod inspections;
pub mod intentions;
pub mod lsp;
pub mod meta;
pub mod model;
pub mod navigate;
pub mod offsets;
pub mod parser;
pub mod project;
pub mod rearrange;
pub mod refactor;
pub mod rename;
pub mod resolve;
pub mod service;
pub mod structure;
pub mod stubs;
pub mod style;

pub use index::{IndexConfig, IndexStats, ProjectIndex};
pub use model::*;

/// Errors of this crate. The app maps them to `forge_core::ForgeError::Other`.
#[derive(Debug, thiserror::Error)]
pub enum PhpError {
    #[error("{0}")]
    Generate(String),
    #[error("io error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("cache error: {0}")]
    Cache(String),
}

pub type Result<T> = std::result::Result<T, PhpError>;
