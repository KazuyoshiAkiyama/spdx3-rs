// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Core library for SPDX 3 documents. The public API so far is [`schema`] and [`json_string`].

#![deny(missing_docs)]
#![deny(unsafe_code)]
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "the document store will use it")
)]

mod block;
mod intern;
mod number;
mod read;
pub mod schema;
#[rustfmt::skip]
mod schema_table;
mod write;

pub use write::json_string;

#[cfg(test)]
mod cases;
#[cfg(test)]
mod random;
#[cfg(test)]
mod tree;
