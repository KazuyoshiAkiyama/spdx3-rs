// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Core library for SPDX 3 documents: [`schema`] and [`json_string`].

#![deny(missing_docs)]
#![deny(unsafe_code)]

// `dead_code`: the document store will use these modules.
#[cfg_attr(not(test), expect(dead_code))]
mod block;
#[cfg_attr(not(test), expect(dead_code))]
mod intern;
#[cfg_attr(not(test), expect(dead_code))]
mod number;
#[cfg_attr(not(test), expect(dead_code))]
mod read;
pub mod schema;
#[rustfmt::skip]
mod schema_table;
#[cfg_attr(not(test), expect(dead_code))]
mod write;

pub use write::json_string;

#[cfg(test)]
mod cases;
#[cfg(test)]
mod random;
#[cfg(test)]
mod tree;
