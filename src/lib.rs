// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads, searches, edits and writes SPDX 3 documents in JSON-LD.
//!
//! [`Document::read`] takes the JSON. [`Document::get`], [`Document::of_class`] and [`Document::find`] give nodes, which are the objects of `@graph`,
//! and [`Node::links`] and [`Node::referrers`] lead from one node to others. [`Document::apply`] makes a [`Change`], and [`Document::write_json`] writes the JSON again.
//!
//! ```
//! use spdx3_rs::{Document, Target};
//!
//! let json = br#"{"@context": "https://spdx.org/rdf/3.0.1/spdx-context.jsonld", "@graph": [
//!     {"type": "software_Package", "spdxId": "urn:app", "name": "app"},
//!     {"type": "software_Package", "spdxId": "urn:zlib", "name": "zlib"},
//!     {"type": "Relationship", "spdxId": "urn:r", "relationshipType": "dependsOn", "from": "urn:app", "to": ["urn:zlib"]}
//! ]}"#;
//! let document = Document::from_slice(json)?;
//! let mut names = Vec::new();
//! for relationship in document.of_class("Relationship").filter_map(|node| node.relationship()) {
//!     if relationship.kind().is_some_and(|kind| kind == "dependsOn") {
//!         for target in relationship.to() {
//!             if let Target::Node(node) = target {
//!                 names.extend(node.object().text("name"));
//!             }
//!         }
//!     }
//! }
//! assert_eq!(names, ["zlib"]);
//! # Ok::<(), spdx3_rs::ReadError>(())
//! ```
//!
//! The SPDX 3 form of JSON-LD is read as it stands. Short ids are not expanded, and other contexts are not applied. [`ReadReport::standard_context`] tells whether the context is an official one.
//! A document is not validated: unknown classes, properties and values are kept.
//!
//! On `wasm32-unknown-unknown`, call [`set_hash_seed`] with a random number before a document of a stranger is read or opened, or a prepared one can take very long.

#![deny(missing_docs)]
#![deny(unsafe_code)]

mod block;
mod build;
mod change;
mod column;
mod find;
mod image;
mod intern;
pub mod limits;
mod links;
mod number;
mod read;
pub mod schema;
#[rustfmt::skip]
mod schema_table;
mod steps;
mod store;
mod value;
mod write;

pub use build::{FinishSteps, Reader};
pub use change::{Change, EditError, Revision, Undo};
pub use find::{Hits, WrongRevision};
pub use image::{ImageError, ImagePieces, ImageReader};
pub use intern::set_hash_seed;
pub use links::{Link, LinkKey, Target};
pub use read::{Limit, ReadError};
pub use store::{Document, ReadReport};
pub use value::{Array, Key, Node, NodeId, Number, Object, Relationship, Text, TextId, Value};
pub use write::{JsonForm, JsonPieces, WriteOptions, json_string};

/// Tests the example of the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[cfg(test)]
mod cases;
#[cfg(test)]
mod model;
#[cfg(test)]
mod random;
#[cfg(test)]
mod tests;
