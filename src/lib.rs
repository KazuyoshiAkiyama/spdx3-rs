// SPDX-FileCopyrightText: 2026 Kazuyoshi Akiyama
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Core library for SPDX 3 documents. It has no public API yet.

#![deny(missing_docs)]
#![deny(unsafe_code)]
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "the document store will use it")
)]

mod block;
mod number;
mod read;

#[cfg(test)]
mod cases;
#[cfg(test)]
mod random;
